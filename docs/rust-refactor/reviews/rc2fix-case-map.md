# rc2fix-1 規則、情況表與「情況表列 → 測試」對照（只改測試，不改產品）

## 規則（不變式）

- **R1** 測試取得某筆命令的 `Armed` 之後、推進 FakeClock 之前，必須已等到「本筆命令的整段回覆已發布」：reader 的 `total_bytes` 達到「基準＋回覆位元組數」，且 RX 視窗結尾 `snapshot_len` 達到「基準＋回覆字元數」。
- **R2** 基準（`total_bytes`、`snapshot_len`）只在 `raw_publication_pending == 0` 時取，兩個數字才指同一個狀態。
- **R3** 只等產品狀態（計數、視窗、在途發布數）；10 秒只是安全網，不是判定依據；不加實時 sleep、不改時間推進量、不改預期值。
- **R4**（R1 的反面規格，不套 R1）刻意驗證「發布在途」語意的節點，以 hook 暫停 reader 發布，`Armed`／`PublicationPending`／`NoCandidate` 序列由測試明確列舉。

產品事實（uart_bridge.rs，已驗證、非猜測）：一次 raw read 先在 `record_rx_activity`（anchor＝讀到時刻）推進 line 活動世代並登記在途發布，等待者此時就會發 `Armed`；回覆文字在 `append_with_time` 才進視窗，並以發布時刻第二次推進活動世代（`4452` 行註解：「該筆發布時會推進活動世代並以發布時間重新武裝靜置」）。時鐘凍結時兩次 anchor 相同、due 相同，等待者只發一次 `Armed`；時鐘在兩次之間被推進，就會多出第二個 `Armed`（anchor＝推進後的時刻）。

## 情況表

維度：回覆注入方式 × reader 狀態（Armed 時回覆是否已發布）× 時鐘推進時機 × 事件序列。

| # | 注入方式 | Armed 時回覆 | 時鐘推進 | 修前結果 | 修後預期（精確） |
|---|---|---|---|---|---|
| C1 | daemon RPC：`on_tx_reply` 一次推入 | 已讀到、未發布 | Armed 後立刻 Q−1 | 第二個 `Armed{55555554,111111109}`（或 `NoCandidate`／`PublicationPending` 取代預期事件） | 先等整段發布；`Armed{0,Q}` → Q−1 `Deferred{Q−1}` → Q `Committed{Q}` |
| C2 | daemon RPC：`on_tx_reply`，中間候選（prompt 後含 log 行） | 同 C1 | 同 C1 | 同 C1 | 同 C1，且 `stdout="X\n<log>"`、`partial=true`、META `candidate_position=middle`、WAL 範圍＝本次 RX |
| C3 | daemon RPC：`push_rx` 漂移 prompt（`arm_drifted_candidate`） | 同 C1 | 中止後越過 Q／期限 | 漂移 prompt 與後續回覆的發布互相交錯 | 漂移 prompt 與回覆各自等整段發布；中止後 `Armed` 前無寫決策記號、evidence 不變 |
| C4 | daemon RPC `file_transfer_rpc`：`on_tx_reply` 對照命令 | 同 C1 | Armed 後 `advance(Q)` 再等 done | reader 於推進後才發布 → `Armed{Q,2Q}`，時鐘不再推進 → 10 秒逾時 | 先等整段發布；`advance(Q)` 後 `done` |
| C5 | sw-core ActorRig：`inject_rx_reader_processed` | 注入呼叫回傳前已計數＋已追加 | Armed 後 | 無缺口（屏障在注入呼叫內） | 不變 |
| C6 | sw-core ActorRig：`dev.push_rx` ＋ 發布 hook／凍結時鐘 | 以 `after_line_publication` hook 等發布；時鐘凍結 | Armed 後 | 無缺口（兩次 anchor 相同） | 不變 |
| C7 | sw-core ActorRig：before_wal／before_watermark hook 暫停 reader（R4） | 刻意未發布 | 明確列舉 | 不適用（規格本身） | 不變 |
| C8 | 無 Armed 的節點（排除路徑、明示 regex、無 RX 期限） | — | — | 不適用 | 不變 |

不需要新測的組合與理由：C5～C8 為既有節點且已證明無缺口（見 `command_exec-audit.md` 與下方逐節點清單）；C3 的組合由 C1 的同一 helper 保證（`arm_drifted_candidate` 與 `arm_with_reply` 共用 `wait_reply_published`）。

## 「情況表列 → 測試」對照

| 列 | 測試（nodeid） | 斷言（精確值） |
|---|---|---|
| C1 | `bc22_rpc_quiet_submit_publish_get_115200`、`…_9600`（經 `arm_candidate`→`arm_with_reply`） | `at==0`、`due==at+Q`、Q−1 `Deferred{at+Q−1}`、Q `Committed{at+Q}`、`stdout=="X"`、決策 META 恰 1 筆 |
| C2 | `bc22_rpc_middle_candidate_meta_matches_rx_wal_range` | `Armed{0,Q}`；Q−1 `Deferred{Q−1}`；Q `Committed{Q}`；`stdout=="X\n[   12.3] eth0: link up"`、`partial==true`、META `candidate_position=="middle"`、`candidate_start==prompt_at`、`wal` 範圍位元組＝回覆位元組 |
| C3 | 下方逐節點清單第 8～21 列 | 決策 META 筆數（0 或恰 1）、`decision_mono_ns==at+Q`、evidence 字面值（`NEW_PROMPT` 或不變）、`command.get` 終態 tuple |
| C4 | `bc22_rpc_file_transfer_does_not_wait_for_q_under_product_quiet`（`file_transfer_rpc.rs`） | 傳輸全程 `clock==0`、無靜置事件；對照命令 `due==at+Q`、`advance(Q)` 後 `status=="done"` |
| C1–C4 的紅燈 | 暫存重現檔（不提交，存證於 `target/rc2/evidence/`）：`bc22_rc2fix1_repro_tmp.rs.txt` | 以 R（reader 停在已計數、未發布）＋ B（等待者停在 Armed 之後）兩道屏障固定排程：`left: Armed { at_ns: 55555554, due_ns: 111111109 }`、`right: Deferred { at_ns: 55555554 }`，與編排者 4×3 log 逐字相同 |
| 修後對照 | `bc22_rc2fix1_green_tmp.rs.txt`（不提交）：reader 於 before_wal／before_watermark 停頓 300 ms | 修好的 helper 下 `Armed{0,Q}`、`Deferred`、`Committed`、`stdout`、`quiet_anchor_mono_ns==0`、`decision_mono_ns==Q` 全成立 |
| 修前 helper 同停頓 | `bc22_rc2fix1_oldstall_tmp.rs.txt`（不提交） | `left: NoCandidate { at_ns: 55555555 }`、`right: Committed { at_ns: 55555555 }`（紅） |
| C4 紅綠 | `red-stall-file-transfer-a0d44285-test.log`／`green-stall-file-transfer-e536bc00.log` | 修前：10 秒逾時「一般命令在 Q 採用後完成」；修後通過 |
| C5–C8 | `command_exec.rs` 既有節點（逐節點清單見 `command_exec-audit.md`） | 不改 |

## 逐節點清單：`crates/sw-daemon/tests/bc22_line_quiet_rpc.rs` 全檔 27 個 `#[test]`（審查 V051-e536bc0-1 補齊；一個 nodeid 一列）

判別條件：節點是否「以第一個 `Armed` 當整段回覆的發布點」，也就是回覆注入之後到第一次推進時鐘之間，有沒有涵蓋「視窗追加」的屏障。

取 Armed 的路徑（全檔唯一的 `LineQuietEvent::Armed` 取用點在 `arm_with_reply`）：

- **P1**＝`arm_candidate`→`arm_with_reply`：`rx_baseline`→`on_tx_reply`→`submit`→`wait_reply_published`→`next_event(Armed)`→斷言 `clock==at_ns`、`running`。修前（`a0d44285`）沒有 `rx_baseline`／`wait_reply_published`，`submit` 之後直接取 Armed。
- **P2**＝`arm_drifted_candidate`：先對漂移 prompt 做 `rx_baseline`→`push_rx`→`wait_reply_published`（此時沒有等待者，不產生 Armed），再走 P1 送出 `pwd`。修前漂移步驟只等 `snapshot_len > published`（不是整段位元組計數），`pwd` 步驟同 P1 的缺口。
- **P0**＝不取 Armed（也不推進時鐘去等 Q）。

「修前缺口」＝修前以第一個 Armed 當整段回覆發布點，之後（Armed 取得後立即）推進時鐘。

| # | nodeid | 路徑 | 修前缺口 | 處理與現行斷言（精確值） |
|---|---|---|---|---|
| 1 | `bc22_rpc_quiet_submit_publish_get_115200` | P1（`submit_publish_quiet_get("", Q_115200)`） | 有 | 經 P1 修正。`at==0`；`due==at+55,555,555`；Q−1 `Deferred{at+Q−1}`、Q `Committed{at+Q}`；`command.get==("done","X",false,None,None)`；COM0 `READY`；命令 TX 列恰 1 筆；決策 META 恰 1 筆：`observation_mode=line_quiet`、`quiet_required_ns=Q`、`quiet_anchor_mono_ns=at`、`decision_mono_ns=at+Q`、`decision_kind=completed`、`candidate_position=tail`、`partial=false` |
| 2 | `bc22_rpc_quiet_submit_publish_get_9600` | P1（`submit_publish_quiet_get(BAUD_9600, Q_9600)`） | 有 | 同第 1 列，Q＝116,666,666 |
| 3 | `bc22_rpc_control_human_input_during_quiet` | P1（PTY console rig） | 有 | 經 P1 修正。human 輸入 `push_input("y")` 是 console 輸入，不是 UART RX，不產生 Armed。`due==at+Q`；`input_pending()==0`；human lane 結算；`session.console_list` ok；Q 前 UART TX `=="printf X\n"`；`clock==at`；無靜置事件；`running`；`finish_at_q`；`("done","X",false,None,None)`；按鍵在命令結束後回放，UART 累計 `=="printf X\ny"` |
| 4 | `bc22_rpc_control_detach_during_quiet` | P1 | 有 | 經 P1 修正。`update_devices(&[])`→`DETACHED`；`clock==at`；無事件；`("error","",false,Some("COMMAND_ABORTED_IN_FLIGHT"),None)`；`advance(3s)` 後終態不變；`command_aborted_in_flight` META 恰 1 筆；決策 META 0 筆；replug 後 `READY`；後續命令 `due==at+Q`、`("done","Y",false,None,None)`；舊命令仍為中止終態 |
| 5 | `bc22_rpc_control_release_during_quiet` | P1 | 有 | 經 P1 修正。`device.release` `ok==true`、`aborted_cmd==true`、`session.state=="RELEASED"`；`clock==at`；無事件；中止終態同第 4 列；`advance(3s)` 後不變、`command_aborted_in_flight` 恰 1 筆、決策 META 0 筆；`device.attach` 後 `READY`；後續命令 `("done","Y",…)` |
| 6 | `bc22_rpc_control_stop_during_quiet` | P1 | 有 | 經 P1 修正。第二筆 `printf Y` 不登記回覆、狀態 `accepted`（排隊）；`shutdown_freeze`＋`shutdown(SAFETY)` `drained==[("t:COM0",true)]`；執行中 `("error","",false,Some("COMMAND_ABORTED_IN_FLIGHT"),None)`、排隊 `("error","",false,Some("FLUSHED_BY_SHUTDOWN"),None)`；`clock==at`；`advance(3s)` 後兩者不變、決策 META 0 筆；UART 結尾 `printf X\n` 且不含 `printf Y` |
| 7 | `bc22_rpc_quiet_wait_session_list_and_cancel` | P1（第一筆）；第二筆 `printf Y` 不經屏障 | 有（第一筆） | 第一筆經 P1 修正。第二筆有 `on_tx_reply(b"printf Y\n", …)`，但該命令在排隊中就被取消、從未送出（斷言 UART 不含 `printf Y`），所以它的回覆不會被推入、沒有 Armed，也不會有發布時序。`session.list` `READY`、`foreground_busy==true`；取消排隊 `canceled`、取消執行中 `canceled`；`clock==at`；無事件；`advance(Q)` 後 `foreground_busy==false`；兩筆終態 `("canceled","",false,None,None)`；執行中命令決策 META 0 筆；UART 結尾 `printf X\n` |
| 8 | `bc22_rpc_abort_cancel_past_q_writes_no_decision` | P2（`abort_then_cross_writes_nothing(Cancel, Q)`） | 有 | 經 P2→P1 修正。共同斷言：READY 時 evidence `==Some(PROMPT)`；中止後 `clock==at`、無事件、`aborted_tuple`、決策 META 0 筆；`advance(Q)` 後決策 META 0 筆且 evidence 不變；終態不變。終態 tuple：`("canceled","",false,None,None)` |
| 9 | `bc22_rpc_abort_cancel_past_deadline_writes_no_decision` | P2（`Cancel`, `advance(3s)`） | 有 | 同第 8 列，時鐘一次越過期限 |
| 10 | `bc22_rpc_abort_detach_past_q_writes_no_decision` | P2（`Detach`, `advance(Q)`） | 有 | 同第 8 列共同斷言；`update_devices(&[])`→`DETACHED`；終態 `("error","",false,Some("COMMAND_ABORTED_IN_FLIGHT"),None)` |
| 11 | `bc22_rpc_abort_detach_past_deadline_writes_no_decision` | P2（`Detach`, `advance(3s)`） | 有 | 同第 10 列，時鐘一次越過期限 |
| 12 | `bc22_rpc_abort_release_past_q_writes_no_decision` | P2（`Release`, `advance(Q)`） | 有 | 同第 8 列共同斷言；`device.release` `aborted_cmd==true`；終態同第 10 列 |
| 13 | `bc22_rpc_abort_release_past_deadline_writes_no_decision` | P2（`Release`, `advance(3s)`） | 有 | 同第 12 列，時鐘一次越過期限 |
| 14 | `bc22_rpc_abort_stop_past_q_writes_no_decision` | P2（`Stop`, `advance(Q)`） | 有 | 同第 8 列共同斷言；`shutdown_freeze`＋`shutdown` `drained==[("t:COM0",true)]`；終態同第 10 列 |
| 15 | `bc22_rpc_abort_stop_past_deadline_writes_no_decision` | P2（`Stop`, `advance(3s)`） | 有 | 同第 14 列，時鐘一次越過期限 |
| 16 | `bc22_rpc_cancel_after_adoption_keeps_decision_and_stays_canceled` | P2 | 有 | 經 P2 修正。採用之後才收到 `command.cancel`：cancel 回 `status=="canceled"`；決策 META 恰 1 筆 `decision_kind=completed`、`decision_mono_ns==at+Q`；evidence `==Some(NEW_PROMPT)`；終態 `("canceled","",false,None,None)` |
| 17 | `bc22_rpc_registry_canceled_before_fence_revoked_writes_no_decision` | P2 | 有 | 經 P2 修正。判定提議之後、採用重驗之前 registry 先 canceled：終態 `("canceled","",false,None,None)`；決策 META 0 筆；evidence 不變 |
| 18 | `bc22_rpc_shutdown_gate_window_past_q_still_commits_decision` | P2 | 有 | 經 P2 修正。`begin_shutdown` 後 `clock==at`、無事件、`running`；`advance(Q)` 後 `done`、`("done","/new",false,None,None)`；決策 META 恰 1 筆 `completed`、`partial=false`、`decision_mono_ns==at+Q`；evidence `==Some(NEW_PROMPT)`；`shutdown` `drained==[("t:COM0",true)]` 後紀錄不變、META 仍恰 1 筆 |
| 19 | `bc22_rpc_shutdown_gate_window_past_deadline_still_writes_deadline_decision` | P2 | 有 | 經 P2 修正。同第 18 列、`advance(3s)`：`error_code=="PROMPT_TIMEOUT"`、`partial==true`；決策 META 恰 1 筆 `deadline`；evidence 不變 |
| 20 | `bc22_rpc_not_aborted_past_q_commits_decision_and_learns_evidence` | P2 | 有 | 經 P2 修正。`advance(Q)` 後 `done`、`clock==at+Q`；決策 META 恰 1 筆 `completed`、`partial=false`、`decision_mono_ns==at+Q`；evidence `==Some(NEW_PROMPT)` |
| 21 | `bc22_rpc_not_aborted_past_deadline_writes_deadline_decision` | P2 | 有 | 經 P2 修正。`advance(3s)` 後 `error_code=="PROMPT_TIMEOUT"`、`partial==true`；決策 META 恰 1 筆 `deadline`；evidence 不變 |
| 22 | `bc22_rpc_quiet_recomputed_after_reattach_with_other_baud_profile` | P1（兩個連線世代各一次） | 有 | 經 P1 修正。前置的 `advance(50ms)` 只在登入／READY 的 `wait_until` 內（取 `rx_baseline` 之前）；兩次 `arm_candidate` 的屏障到 `finish_at_q` 之間沒有其他時鐘推進。舊世代 `due==at+Q_115200`、`finish_at_q`；pin `slow` 後新世代 `due==at+Q_9600`、`finish_at_q`；兩筆 `("done","X",…)`／`("done","Z",…)`。取基準時 READY 已成立，FakeDevice 的登入回覆以單次 `push_rx` 入佇列、reader 單次 `read`（緩衝 8192 bytes，`uart_bridge.rs`）即取走整個佇列；「基準前仍有未讀 RX」的理論缺口屬審查 Low V051-e536bc0-2（全檔所有 P1 節點相同前提，本輪不修） |
| 23 | `bc22_rpc_product_quiet_not_polluted_by_zero_rig` | fast／slow 各走 P1；legacy rig 為 P0 | 有（fast／slow） | fast／slow 經 P1 修正。legacy rig（`ServiceRig::ready_shell`，Q 覆寫 0）另有一筆裸 `on_tx_reply`＋`submit`＋`wait_status(done)`：不取 Armed、其時鐘全程不推進、`assert_no_event(legacy_events)`，沒有缺口。三個 `ServiceRig` 各有自己的時鐘。斷言：`quiet_override` legacy `Some(0)`、fast／slow `None`；`fast_due==fast_at+Q_115200`、`slow_due==slow_at+Q_9600`；legacy `("done","X",false,None,None)`；legacy 完成時 fast／slow 仍 `running`；各自 `finish_at_q`；fast／slow `("done","X",…)` |
| 24 | `bc22_rpc_middle_candidate_meta_matches_rx_wal_range` | P1（自訂回覆位元組，`arm_with_reply`） | 有（本節點原本自己 `on_tx_reply`＋`submit`＋`next_event(Armed)`，編排者 4×3 的失敗點） | 改走 `arm_with_reply`。`Armed{0,Q}`、`due==at+Q`；`finish_at_q`；`("done","X\n[   12.3] eth0: link up",true,None,None)`；決策 META 恰 1 筆：`candidate_position=middle`、`decision_kind=completed`、`partial=true`、`quiet_required_ns=Q`、`quiet_anchor_mono_ns=at`、`decision_mono_ns=at+Q`、`candidate_start==prompt_at`、`candidate_end==prompt_at+len(PROMPT)`、`cut_start==prompt_at`；WAL 範圍位元組恰為回覆位元組；`rx_from＝命令前已發布字元數`；`wal_through_seq＝最後一筆 RX 列`；META 在其涵蓋的 RX 之後寫入 |
| 25 | `bc22_rpc_excluded_paths_do_not_wait_for_q` | P0 | 無（不適用） | 不取 Armed、不推進時鐘：background／`completion_regex`／`self_test`／`recover`／`interactive` 全部立即完成；`rig.clock.mono_ns()==0`；`assert_no_event`。只有「無事件」斷言，不會因發布時序而紅；每筆回覆的完成條件都是該命令自己的終態（`wait_status`／RPC 回覆），下一筆才登記回覆 |
| 26 | `bc22_rpc_excluded_reboot_does_not_wait_for_q` | P0 | 無（不適用） | `reboot` 先於一般完成判定分流：`done`、`partial==false`、`error_code`／`recovery_action` 為 null；`clock==0`；`assert_no_event`；不取 Armed |
| 27 | `bc22_rpc_excluded_passthrough_does_not_wait_for_q` | P0 | 無（不適用） | passthrough：attach 零 TX 停在 `ATTACHED`，沒有任何 RX 注入；`advance(30s)` 發生在任何 RX 與 `submit` 之前，之後 `Tick` 升 `READY`；之後命令 `("done","bootcmd=x",false,None,None)`、`clock==ready_at`；`assert_no_event`；不取 Armed |

機械核對（本輪）：`#[test]` 函式 27 個，與本表第 1～27 列的 nodeid 逐一相符、各恰出現一次（核對指令與輸出見 `target/rc2/evidence/case-map-coverage-check.log`）。

## 逐節點清單：`crates/sw-daemon/tests/file_transfer_rpc.rs`（本輪回報補列，brief 範圍外多修一處）

全檔 7 個 `#[test]`；只有一個節點使用產品 Q 測試台（`build_product_line_quiet` 在該檔僅第 424 行出現一次）。

| # | nodeid | 路徑 | 修前缺口 | 處理 |
|---|---|---|---|---|
| 1 | `bc22_rpc_file_transfer_does_not_wait_for_q_under_product_quiet` | 傳輸段 P0；對照命令為 P1 的內聯版本（`rx_baseline`→`on_tx_reply`→`submit`→`wait_reply_published`→`events.recv_timeout`） | 有（對照命令 `submit` 後直接取 Armed，再 `advance(Q)`；停頓下 reader 於推進後才發布 → `Armed{Q,2Q}`，時鐘不再推進 → 10 秒逾時） | 已修（C4）；斷言不變：傳輸全程 `clock==0` 且無靜置事件；對照命令 `due==at+Q`、`advance(Q)` 後 `done` |
| 2～7 | `file_push_and_pull_rpc_end_to_end`、`file_pull_local_write_error_matches_python_via_rpc`、`session_log_dir_create_error_matches_python_via_rpc`、`file_rpc_rejections_have_no_side_effects`、`file_rpc_rejected_during_boot_quiet_returns_autoboot_quiet_zero_tx`、`file_pull_over_rx_window_succeeds_od80_df26` | 不使用產品 Q 測試台：全部為 `ServiceRig::ready_shell()`，預設 `line_quiet_override: Some(0)`（`service_rig.rs`），不武裝、不發 `Armed` | 無（不適用） | 不改 |

## 全 repo 掃描範圍（本輪補搜）

對 `crates/*/tests`、`crates/*/src` 搜尋 `build_product_line_quiet`、`production_line_quiet`、`LineQuietEvent::Armed`、`set_line_quiet_override_for_test`、`set_line_quiet_hook_for_test`：測試端使用者只有三個檔案——`crates/sw-core/tests/command_exec.rs`（逐節點見 `command_exec-audit.md`，缺口 0）、`crates/sw-daemon/tests/bc22_line_quiet_rpc.rs`（上表 27 列）、`crates/sw-daemon/tests/file_transfer_rpc.rs`（上表）；其餘命中為產品原始碼（`uart_bridge.rs`、`session_manager.rs`）與兩個測試台 support（`crates/sw-core/tests/support/mod.rs`、`crates/sw-daemon/tests/support/service_rig.rs`）。沒有其他測試檔有同一缺口。

`command_exec-audit.md`（sw-core 逐節點稽核，562 個權威 nodeid 驗證）與 `target/rc2/evidence/` 的 log 沿用第 1 輪，不納版控；本檔只列入版控，供審查者與編排者以 commit 綁定。
