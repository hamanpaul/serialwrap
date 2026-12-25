> 審查者：claude-fable-5-2（codex 額度用完期間代理，2026-12-24 編排者依額度調派）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-f8730cc-1 | High | 已修 f75af2a2 | 0 | `keep_rescue` 加上「這塊 RX 之前不是開機週期外的已確認 READY」。回歸 `i325_r6_rescue_lease_after_confirmed_ready_invalidated_by_next_boot` 在起點產品碼紅 2 格、HEAD 綠。R5 沒有退步，理由見 B 段開頭。 |
| V053-f8730cc-2 | High | 已修 2c825fb4（測試 e3037d61、4c888db8） | 0 | op、登入 run、READY recover 在途時保留旗標；`reboot_recovery_tick` 與 `reprobe_tick` 改看 `boot_lease_holds()`。兩支回歸在起點紅（8 格、4 格）。 |
| V053-f8730cc-3 | Medium | 已修 51ea4434（測試 e3037d61、360449c6） | 0 | lease 期間不做非強制 expire、不因已失敗而收斂，結束後期限重新起算。原情境已修，但修法帶出新缺陷，見 V053-5ed3fed-1。 |
| V053-f8730cc-4 | Medium | 已修 365ca05a | 0 | `tcp_mirror_guard_allows_new` 接受 reboot 恢復中的 RECOVERING。`self_heal` 與 `restore_retained_human` 各自另有 READY／ATTACHED 條件，RECOVERING 不新授 raw owner。TCP 兩格在起點紅。 |
| V053-f8730cc-5 | Medium | 已修 2c825fb4（測試 e3037d61、5ed3fed5） | 0 | 每個事件分派結尾都呼叫 `resume_after_boot_lease`；recover 的 ReadyKeys 分支在 DF-20 之後先評估。pending 變體已修；failed 變體漏掉，列為 V053-5ed3fed-1。 |
| V053-f8730cc-6 | Low | 未修 | 1 | 依 brief 留 low-backlog。 |
| V053-f8730cc-7 | Low | 未修 | 1 | 依 brief 留 low-backlog。靜態看，事件結尾的 resume 會在 drain 那個事件（或在途 op 結束時）清掉旗標，實質已被涵蓋；未實測。 |
| V053-f8730cc-8 | Low | 未修 | 1 | 依 brief 留 low-backlog。 |

## B 新發現

### 審查清單逐點結果

- **第 0 點**：登記類不列 finding，清單在「既有碼待辦」。
- **第 1 點（R1～R11 與反例）**：除 V053-5ed3fed-1 外未見違反。
  - lease 開著時板子再重開（READY 與 RECOVERING）：lease 存活期間 `pending` 不會被清掉，`keep_rescue` 為真，不撤銷。
  - 倒數行分段到達：banner 以「前一段尾巴＋本塊」比對，第二塊到齊時再 arm 一次，lease 不撤銷、`owner_gen` 不變。
  - lease 到期時仍在 bootloader：`LeaseExpiry` timer 與 tick 兩條路都在同一事件收斂。
  - human 在倒數期間打字：PTY 與 TCP 都回 busy，raw owner 不變。
  - quiet 結束：pending 變體正確；failed 變體有缺陷（V053-5ed3fed-1）。
  - 旗標保留期間再開一般 lease：op 在途時回 `SESSION_BUSY`，無新問題。
- **第 2 點（DF-20）**：沒有退步。開機前的一般 lease 照舊失效；ATTACHED 救援 lease 升為已確認 READY 後也失效。`rpc_console::df20_send_with_pre_recover_or_reboot_id_not_found_zero_tx` 在 `rpc_console`（55 passed）內通過。
- **第 3 點（recovery 與 lease 不同時送 TX）**：lease 作用中，以及結束後尚未評估的期間，`reboot_recovery_tick` 與 `reprobe_tick` 都早退。lease 結束之後的殘留見 V053-5ed3fed-1 與「既有碼待辦」第 2 項。
- **第 4 點**：已實跑，見下方「實跑命令與最後一行」。

### 已核對、不成立的疑點

- `execute_gate_reject` 改寫後與原本等價：`agent_gate_active` 就是先 expire 再看 `quiet_active || pending`，非 lease 路徑仍先 expire。
- R5 沒被 F1 修法打破：reboot 命令 TX 結算時（`reboot_tx_settled`，session_core.rs:8104）就 arm 了 `pending`，證據等待期間仍算開機週期。
- 非強制 expire 的入口（tick、submit gate、file push、execute gate）都已擋。M-b3、M-c2 確實走不到：file push 先被同函式的 submit gate 擋下。
- 事件結尾的 resume 不會在 `finalize=false` 的路徑生效：那些路徑都在交接凍結中，被 `handoff_frozen()` 擋住。
- 2c825fb4 改的 F5 斷言不算放寬：ATTACHED 鎖定狀態下 recover 的實際回應就是 `error_code=SESSION_NOT_READY`、`recovered:false`、`last_error=BOOTLOADER_STUCK`（探針 D 實測），零 TX 斷言仍在；該測試是本輪新增的。
- 本輪 8 支新測試在起點產品碼確實會紅：把四個產品檔換回 f8730cc3、跑 HEAD 的測試檔，結果 `15 passed; 8 failed`，紅格與實作者回報一致。

### 實跑命令與最後一行

HEAD 5ed3fed5，工作樹乾淨。

| 項目 | 命令 | 結果 |
|---|---|---|
| sw-core | `heavy-slot serialwrap-v053 nice -n 10 cargo test --locked -p sw-core --features test-fakes --test …（15 個）--no-fail-fast` | `rc=0`，15 個 target 全部 `test result: ok`，共 549 passed |
| sw-daemon | 同上，`-p sw-daemon --all-features --test i325_boot_interrupt_pty_daemon --test dispatch --test rpc_console --test i326_uboot_pty_daemon` | `rc=0`：dispatch 248 passed／1 ignored、i325 daemon 2、rpc_console 55、i326 daemon 1 |
| Windows 交叉 check | `cargo check --locked --target x86_64-pc-windows-gnu -p sw-core -p sw-daemon --all-features` | `Finished dev profile … in 4.14s`，`rc=0` |
| 契約 | `python3 -m tools.contracts check` | `rc=0` |
| policy | `python3 -m policy_check --repo .` | `rc=0`，末行 `133 code(s) across 2 namespace(s) documented.` |
| settle 變體 | `SERIALWRAP_TEST_SETTLE_DELAY_MS=actor=100`、`reader=100`，各跑 core 與 daemon 的 i325 | core 兩次都 `23 passed`；daemon 兩次都 `2 passed` |

sw-core 的 15 個 target 與通過數：i325 23、session_core_lease 79、lease_selftest 34、quiet_gate_p7 10、session_core_quiet_p7 21、login_quiet 41、session_core 90、tx_writer 67、session_core_reprobe_p7 29、rescue 11、i364_gate 34、i326_bootloader_lock 22、tcp_console_lease 27、i363_quiet_starvation 60、expect_reboot_chained 1。

Python 測試：本輪 diff 沒有新增或修改 Python 測試檔；`regression/tests` 只有 `cwd_restore_check.py`，沒有可收集的測試。改跑讀到本輪改動檔案的 12 個檔，以 light-slot 每次 2 檔、`-p no:cacheprovider`：

| 檔案 | 最後一行 |
|---|---|
| `test_contracts_catalog.py`、`test_contracts_rpc_schema.py` | `1 failed, 194 passed`（紅的是第 0 點的 `test_bc_real_five_bcs_registered`） |
| `test_contracts_skill_section.py`、`test_changelog_fragments.py` | `10 passed` |
| `test_contracts_validate.py`、`test_contracts_doc_errata.py` | `77 passed` |
| `test_regression_bootloader_not_ready.py`、`test_skill_cmd.py` | `18 passed` |
| `test_rust_contract_coverage.py`、`test_acceptance_cases.py` | `3 failed, 126 passed`（第 0 點的 2 支，加 `test_regression_cases_match_registry`，見「既有碼待辦」） |
| `test_p1oc_docs.py`、`test_contracts_cli_schema.py` | `74 passed` |

沒有跑的：兩個 crate 的整包、完整 pytest、brief 禁止清單內的項目。

探針做法：`git archive HEAD` 匯出到自己的暫存目錄，在匯出副本的 i325 測試檔尾端加探針，用獨立 target 子目錄建置；對照組把四個產品檔換成 f8730cc3。沒有動工作樹。

### Finding

**V053-5ed3fed-1 [Medium]** `crates/sw-core/src/session_core/lease_p6.rs:869`、`crates/sw-core/src/session_core.rs:11456-11457`、`crates/sw-core/src/session_core.rs:11152-11168` — READY 再確認在 lease 開之前已失敗時，lease 作用中或剛結束時下 `session recover` 會把救援鍵送進 U-Boot。這是 51ea4434 引入的回歸。

- **成因**：51ea4434 讓 `converge_failed_reconfirm_at_bootloader` 在 `boot_lease_holds()` 期間不收斂（這是 -3 要的），但 `resume_after_boot_lease` 的 `ready_cycle` 只看 `quiet.pending`。failed 變體（`pending=false`、`failed=true`）在 lease 結束或被 recover 失效時直接返回，要等下一個 tick 才補收斂。
- **輸入**（探針 A、B，前置沿用 360449c6 那支測試）：
  1. 非同步 reboot，收到 banner；170 秒後第二個 banner 與倒數行（quiet 延到 350 秒）。
  2. 再 131 秒，READY 再確認以 300 秒期限結束：`ready_reconfirm_failed=true`、quiet 仍有效、state READY。
  3. `interactive_open(allow_attached)` 拿到 boot_interrupt lease，送一個空白鍵停住 autoboot，尾行 `=> `。
  4. 每 30 秒 `interactive_status` 續約共 120 秒，quiet 已結束。此時 state=READY、failed=true、pending=false、last_error 為空。
  5. （A）lease 仍開著就 `session recover`（不帶 force）；（B）`interactive_close` 後不推進時鐘立刻 `session recover`。
- **預期**：零 TX，回 `recovered:false`、`last_error=BOOTLOADER_STUCK`。依據是 BC-37 U5／L5，以及本輪 f47ef09a 寫進文件的句子「lease 開著時下 `session recover`…板子停在 U-Boot 時不帶 `--force` 回…零 TX，不會把救援鍵送進 U-Boot」（SKILL.md:118、changelog 第 11 行）。
- **實際（HEAD）**：`PROBE-A recover fx=["StartOp"] sync_reply=None state=Str("READY") last_error=Null`，B 相同，且 close 後 state 仍是 READY。
- **對照（f8730cc3 產品碼、同一輸入）**：`recover fx=[]`、`state=ATTACHED`、`last_error=BOOTLOADER_STUCK`，零 TX。
- **測試為何沒抓到**：`i325_r7_failed_reconfirm_does_not_converge_during_lease` 在 close 後先 `advance(1 s)` 才斷言，quiet 也還沒結束。
- **確切修法**：
  - `lease_p6.rs:869` 改為 `let ready_cycle = self.state == SessionState::Ready && (self.quiet.pending || self.quiet.failed);`。failed 且尾行是 bootloader 尾行時同一事件內 `converge_bootloader_stuck`；尾行不是時，`restart_reconfirm_deadline` 對非 pending 本來就不動作。
  - 不要拿掉 `session_core.rs:11457` 的 lease 判斷，那是 -3 的修正，由 360449c6 釘住。
  - 補測試：failed 變體、quiet 已結束 ×（close 後不推進時鐘即 recover、lease 作用中 recover、`LeaseExpiry` timer 到期），斷言零 `StartOp`／`StartLogin`、state=ATTACHED、last_error=BOOTLOADER_STUCK。
  - 360449c6 那支在 close 之後改成不推進時鐘就斷言已收斂。

**V053-5ed3fed-2 [Low]** `crates/sw-core/src/session_core.rs:11158-11169`、`sw_core/assets/skill/SKILL.md:118`、`sw_core/assets/skill/SKILL_WINDOWS.md:304` — lease 作用中、`interactive_send` 在途、尾行是 `=> ` 時下 `session recover`，仍會發出救援鍵，與本輪文件的無條件說法不符。

- **輸入**（探針 C）：只有 `ready_reconfirm_pending` 的 READY，開 boot_interrupt lease，收到 banner、倒數行、`=> `；`interactive_send "x"` 尚未 `OpFinished`；`session recover`。
- **實際**：`PROBE-C recover fx=["StartOp"] state=Str("READY")`。DF-20 使 lease 失效後，`resume_after_boot_lease` 因 `foreground` 在途而延後，state 仍是 READY，走 ReadyKeys。
- **標 Low 的理由**：f8730cc3 行為相同，不是回歸；窗口是 send 在途的毫秒級；BC-38 `approval_conditions` 寫「先做同一個評估」，可讀成含延後；只有兩份 SKILL 的句子寫成無條件。實作者 SPEC-GAP 2 只列了「尾行不是 bootloader」那一格，這格沒有交代，請編排者一併裁決。
- **修法二擇一**：
  - 程式擋下：ReadyKeys 分支在 resume 之後，若 `boot_lease_resume` 仍為真且 `bootloader_evidence()` 有值，不發救援鍵，回 `recovered:false`，等在途 op 結束再收斂。
  - 維持行為：兩份 SKILL 與 BC-38 補上「send 在途時例外」，並加一格測試釘住。

## 既有碼待辦（不計入結論）

1. **待登記（第 0 點，整合時處理）**：
   - `coverage_map` 與 L1 鎖：本輪 8 支（`i325_r6_rescue_lease_after_confirmed_ready_invalidated_by_next_boot`、`i325_r7_lease_end_with_send_in_flight_converges_after_op_finished`、`i325_r7_ready_reconfirm_deadline_paused_during_long_lease`、`i325_r8_human_priority_in_recovering_tcp_and_pty`、`i325_r7_lease_end_converges_within_same_event`、`i325_r7_send_in_flight_after_quiet_ended_no_recovery_tx`、`i325_r7_failed_reconfirm_does_not_converge_during_lease`、`i325_r7_force_recover_while_lease_open_matches_attached_force`），加前輪 17 支。
   - 三支釘值測試：`test_bc_real_five_bcs_registered`、`test_od99_real_universe_has_adjudicated_l1_or_python_nodes`、`test_stage2_contract_ids_have_locked_rust_coverage_not_stage1_python`（本次實跑皆紅，屬預期）。
   - `tests/test_acceptance_cases.py::test_regression_cases_match_registry` 紅。單跑的斷言訊息顯示只缺 `f9-reboot-boot-interrupt-lease` 與 `f9-uboot-interrupt-not-ready` 兩個 case id。本輪 diff 沒有動 `regression/` 與 `tests/acceptance/`，brief 禁止實作者改 `tests/acceptance/**`，前輪也是同樣處置，故不列 finding。
2. **RECOVERING 下 lease 結束時尾行還不是 `=> `，之後才停在 `=> `**：`reboot_recovery_tick`（`session_core.rs:11549-11589`）起 login run 前不看尾行，quiet 結束時發 `StartLogin`。EnsureReady 第一步 `probe_prompt` 是先送空 Enter 再等回應（`login_fsm.rs:842-845`），U-Boot 會重複 agent 在 lease 裡下的最後一個命令，之後才依 U1 收斂。
   - 探針 E（同步 reboot → 開 lease → banner、倒數行 → 送空白鍵 → close 先處理、`=> ` 同一秒內才到）：HEAD 在第 180 秒發 `StartLogin`；f8730cc3 零 TX，只因評估晚了一個 tick。
   - 探針 G（close → tick → `=> `）：兩版都在第 179 秒發 `StartLogin`。
   - 探針 F（READY 同一序列）：兩版都零 TX 並收斂，因為 READY 再確認在寫入前有 `target_still_valid` 看尾行。
   - 不列 finding 的理由：R7 字面只要求「lease 結束當下」判斷，送一次 probe 再依 U1 收斂合乎字面；本輪把評估提前到同一事件正是前輪 -5 指定的。
   - 建議強化：`reboot_recovery_tick` 起 login run 之前先看 `bootloader_evidence()`，命中即 `converge_bootloader_stuck`，並核對 i326 T17；或只在 lease 結束後的這段恢復期間加這個檢查。
3. **SPEC-GAP 1**：READY 再確認期限重新起算的 120 秒是實作者自選值，待編排者確認。
4. 前輪所列仍在：f9 回歸案例的離線替身與上板驗證、`handoff_stop` 環境前置、`i326_bootloader_lock.rs` 的 `unused_mut` 警告、policy R-19／R-22 advisory。

## 對裁決的異議（不計入結論）

R7 建議補一句：reboot 恢復在 boot_interrupt lease 結束後、送出第一個 probe 之前，尾行是 bootloader 尾行時零 TX 收斂（比照 L4 對 ATTACHED 的要求）。

具體危害情境：同步 reboot 後 agent 開 lease，送出 `sf erase 0 +0x2000000\r` 之後立刻 `interactive-close`。close 當下尾行是命令回顯，不是 bootloader 尾行；`=> ` 稍後才回來；quiet 結束時 daemon 送一個空 Enter，U-Boot 重跑 `sf erase`。這與 BC-37 T2 要防的是同一件事，只差 session 還沒被鎖定。

結論：需修正
