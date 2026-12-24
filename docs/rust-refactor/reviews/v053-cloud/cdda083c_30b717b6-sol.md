> 審查者：claude-fable-5-2（codex 額度用完期間代理，2026-12-24 編排者依額度調派）

> 審查者：claude-fable-5-2（codex 額度用完期間代理）。審查對象 fix/326-uboot `cdda083c..30b717b6`，HEAD `30b717b6`；工作樹全程乾淨，沒有修改任何檔案。

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-cdda083-1 | High | 未修（部分修正 659e68f7＋ecd135b2） | 1 | 上輪表列的四格（A、B、C、E）已是零 TX。659e68f7 照上輪的「確切修法」實作，是那個修法本身不夠：同一類失敗仍可重現，詳見下方。 |
| V053-cdda083-2 | Medium | 已修 659e68f7 | 0 | `tick` 依狀態收斂。兩支新測試在拿掉修正時轉紅。探針確認 human 持續打字與 agent lease 開著時也收斂，輸入與 lease 不受影響。 |
| V053-cdda083-3 | Low | 未修 | 1 | `r2f2d4-case-map.md` 的 BC-22 列 125、126 仍描述舊 fixture。Low，不擋放行。 |

### V053-cdda083-1 仍未修完的部分

**成因**
- 本輪的檢查（`crates/sw-core/src/session_core.rs:8416-8425`）只在「送出當下尾行是 bootloader 尾行」時擋下。
- 解除條件（`:7907-7914`）沒有變：quiet 被 arm 或尾行像 prompt 就解除。`U-Boot> ` 本身含 `U-Boot` 字樣，所以 prpl 清單的板子每重畫一次 prompt 就解除一次。
- 解除之後，只要 prompt 後面多了字元（打到一半的命令、執行中命令的回顯行、進度輸出），尾行就不符合 `^U-Boot> $`／`^=> $`，`start_auto_reprobe` 照舊先送 `\n`。
- log 不停的重探路徑（`reprobe.rs:243-262`）同樣不受限：`PROMPT_UNAVAILABLE` 在適用集合內。

**實測**（探針放在 `git archive 30b717b6` 的複本，ActorRig、FakeClock；前置都是首次 attach 後已 `BOOTLOADER_STUCK`，之後假板不回應空 Enter）

| 探針 | profile | STUCK 之後的輸入 | 之後推進 | daemon 自行送出的 TX |
|---|---|---|---|---|
| P2 | prpl（`U-Boot> `） | 注入 `\r\nU-Boot> `；1 秒後注入 `nand erase.chip`（打到一半，沒有換行） | 260 s | `\n` × 7 |
| P5 | prpl | 注入 `\r\nU-Boot> `；1 秒後注入 `sf erase 0 +0x2000000\r\n`（已執行、尚未回 prompt） | 260 s | `\n` × 7 |
| P8 | prpl | agent 開 `interactive-open --allow-attached`，送 `printenv ver`（假板回含 `U-Boot` 的輸出與 `U-Boot> `）；重開 lease 後送 `sf erase 0 +0x2000000`（假板只回顯） | 260 s | `\n` × 7 |
| P3 | brcm（`=> `） | 注入 `tftpboot…\r\nLoading: ###…#\r\n\t #`，之後每秒一個 `#` | 第 30 秒送出 | `\n`、`sh\n`、`echo __READY__5eed0000\n` |
| P1 | brcm | 同 P3 的第一塊，之後沒有輸出 | 70 s | `\n` × 6 |

- 預期（U7）：板子仍在 bootloader，零 TX。
- 後果：
  - P2 的空 Enter 會把還沒確認的命令送出執行。
  - P5、P8 的空 Enter 留在 UART FIFO，命令結束後 U-Boot 讀到空行就重複上一個命令。
  - P3 連 `post_login_cmd` 與 ready probe 都打進 U-Boot。
  - 假板不回應所以重探多次，實機上第一個 `\n` 就造成後果。
- 基準對照：P2、P5 在 `e2f97148` 上實跑，新增 TX 都是 `[]`，維持 `BOOTLOADER_STUCK`。Python 基線遇 banner 只 arm quiet（`sw_core/session_manager.py:4561-4564`），不重置重探。
- 主證據是 P2、P5、P8：解除由 bootloader prompt 自己觸發，既不是開機 banner，也不是正常 prompt。P1、P3 的解除是寬鬆的 `prompt_regex` 命中 `\t #`，可說符合 U7 字面，屬邊界；兩格在基準上到不了前置，沒有對照。
- 觸發條件：
  - human 最後一次按鍵後 60 秒內不會重探。
  - P8 走的是 SKILL 寫給 agent 的脫困路徑，沒有這 60 秒。P8 另外顯示第一個 lease 在 `printenv` 輸出後就失效（`INTERACTIVE_NOT_FOUND`），這是既有的 DF-20 行為，所以探針重開了一次。
- SKILL 與 BC-37 目前寫「之後 daemon 不會自動送空行」，與上表不符。
- 實作者在 SPEC-GAPS 列了這項殘留，但目前沒有裁決把它定為已知限制。

**建議**（同類問題已是第 2 輪，建議先定規則與情況表再實作；以下沒有實作驗證）
1. 解除當下尾行是 bootloader 尾行時不解除。這擋掉 `U-Boot> ` 重畫與單塊到達的 `printenv`，P2、P5、P8 回到零 TX。
2. 解除之後、READY 之前，任何一塊 RX 讓尾行又變成 bootloader 尾行，就立即回到同一出口，不等到送出前才看。之後 prompt 後面多出的字元不再影響結果。
3. `bootloader_stuck_epoch` 成立期間不走 log 不停的重探路徑（擋 P3）。
4. P1 無法由尾行區分真假 prompt，需要裁決：要求別的證據，或登記為已知限制並修正 SKILL 的說法。
5. 情況表每列一支測試，至少涵蓋上表五格與「真的開機到 shell 仍回 READY」。

## B 新發現

### 審查清單逐點結果

| 點 | 結果 |
|---|---|
| 0 登記 | 不列 finding，清單見「既有碼待辦」。 |
| 1 U1～U8 與反例 | U1～U6、U8 通過；U5 的各入口（含 reboot 恢復與 `U-Boot> ` 自撤銷的三條路徑）都收斂到同一出口。U7 未通過，見 A。四種反例的既有測試都綠；本輪新增的三處判斷共用同一個 `bootloader_tail`，沒有新增誤判面。 |
| 2 正常 shell 不被誤判 | 通過。三處新判斷都要求尾行是 bootloader 尾行才動作；`i326_bootloader_login` 的正常尾行測試實跑綠。 |
| 3 U7 後正常開機回 READY | 通過。`i326_u7_boot_to_shell_after_release_back_at_bootloader_ready` 與兩支既有的重新開始測試實跑綠。 |
| 4 實跑 | 全部在 HEAD `30b717b6`、工作樹乾淨下執行，結果見下表。 |

| 項目 | 命令（節錄） | 最後一行 |
|---|---|---|
| 驗收 2（sw-core） | `heavy-slot serialwrap-v053 nice -n 10 cargo test -p sw-core --features test-fakes --test i326_bootloader_login --test i326_bootloader_session --test login_fsm_full --test login_quiet --test i361_login_prompt_under_log --test i356_login_wait_cleaned --test session_core_login --test session_core_login_exc_p7 --test session_core_login_retention --test reprobe --test session_core_reprobe_p7 --test recover_p7 --test rescue --test i353_recover_reprobe --no-fail-fast` | 14 個 target、291 passed、0 failed，rc=0 |
| 驗收 3（sw-daemon） | `heavy-slot … cargo test -p sw-daemon --all-features --test i326_uboot_pty_daemon --test dispatch --test i361_busy_reprobe_e2e --no-fail-fast` | 253 passed、0 failed、1 ignored，rc=0 |
| i326 三檔，`actor=100`／`reader=100` | `SERIALWRAP_TEST_SETTLE_DELAY_MS=… light-slot cargo test …` | 兩種延遲都是 login 15、session 26、daemon 1 passed，0 failed |
| Windows check | `heavy-slot … cargo check --locked --target x86_64-pc-windows-gnu -p sw-core -p sw-daemon --all-features` | `Finished dev profile`，rc=0 |
| 契約 | `python3 -m tools.contracts check` | `{"findings":[],"ok":true,…}`，rc=0 |
| policy | `python3 -m policy_check --repo .` | rc=0；R-19、R-22 為 warn |
| 錯誤碼 | `python3 scripts/rust/gen_error_codes.py --check` | `gen_error_codes --check: OK` |
| 新案例的 Python 測試 | `light-slot python3 -m pytest -q tests/test_regression_bootloader_not_ready.py regression/tests/cwd_restore_check.py` | `15 passed, 8 subtests passed in 0.13s` |
| registry 測試 | `light-slot python3 -m pytest -q tests/test_acceptance_cases.py::test_regression_cases_match_registry` | `1 failed`，唯一差異是 `f9-uboot-interrupt-not-ready` 未登記（與上輪相同） |
| 拿掉修正的紅燈抽查 | 複本的 `session_core.rs` 換回 `cdda083c` 版，跑 `--test i326_bootloader_session` | `16 passed; 10 failed`：紅的正是本輪 10 支新測試，護欄那支維持綠 |

- 本輪沒有新增或修改 Python 測試檔。
- V053-cdda083-2 的兩支補充探針：
  - P6：READY 後重開停在 `=> `，human 在 raw console 每 5 秒打一個字。第 300 秒收斂為 `BOOTLOADER_STUCK`，daemon 零 TX，之後 human 的 `printenv` 照常送出。
  - P7：再確認待辦期間 agent 開 lease。期限到時同樣收斂，lease 仍在，`interactive_send` 回 ok。
- 沒有實跑、引用實作者回報的項目：
  - G1～G8 逐處改壞（我只做了整檔換回的抽查）。
  - sw-core 與 sw-daemon 整個 crate。
  - `handoff_stop` 兩支既有紅燈。
  - `check_cfg_boundary`、`regen_lock --check`。
  - 契約類 pytest 的 301 passed／3 failed。
- 契約核對：`session_last_errors.yaml` 的 `set_by`／`cleared_by` 行號（11267、7358、8196、7912）與 HEAD 相符。
- 測試核對：e02c94d4 唯一被改的既有行是把斷言的樣式參數化，沒有削弱。新測試都等明確事件，沒有固定睡眠。
- 探針原始碼與 log 在 `/tmp/sw.mljhnp/logs/`（`zz_probe_r2.head.rs`、`zz_probe_r2.base.rs`、`probe-r2.log`、`base.log`、`p6.log`、`p8.log`、`mut.log`）。探針用的 target 目錄已刪除。

### V053-30b717b-1 [Low] `crates/sw-core/src/session_core.rs:11462`、`:11309-11323` — reboot 恢復的 probe 在關機時被取消，尾行是 bootloader 尾行就改判 `BOOTLOADER_STUCK`

- 這項是讀碼推論，沒有重現。
- 路徑：
  1. 關機的停止流程保留 `login_run`（`:2587-2599`），並以 `cancel_shutdown_waits` 讓 RX 等待以 `Cancelled` 結束（`:3010`）。
  2. 此時 state 是停止流程設的 `RECOVERING`，`reboot_login_finished` 的守門會通過。
  3. 本輪之前這個結果不做任何事；現在尾行若是 bootloader 尾行，就設 `BOOTLOADER_STUCK` 並在停止途中把 state 改成 `ATTACHED`。
- 影響：停止收尾仍會轉 `DETACHED`（`:9005-9010`），但關機回覆裡的 session 是 `DETACHED`＋`BOOTLOADER_STUCK`，契約的 `states` 只列 `ATTACHED`。daemon 隨即結束，沒有後續動作。
- 需要的條件：恢復迴圈的 probe 正在等回應、板子不回、尾行是先前留下的 `=> `，同時收到關機。
- 其他停止（拔除、release、bind、clear、改指）會先取走 `login_run`（`:2601`），晚到的結果在 `login_finished` 被丟棄，到不了這裡。
- 修法：`bootloader_abort_as_stuck` 加上 `!self.shutdown_requested && self.stop.is_none()`，與 `converge_failed_reconfirm_at_bootloader` 的守門一致。

本輪修正沒有引入 High 或 Medium 的新缺陷；擋放行的是 A 的 V053-cdda083-1。

## 既有碼待辦（不計入結論）

**待登記（編排者整合時處理）**
- Rust 新節點：`i326_bootloader_login` 15 個、`i326_bootloader_session` 26 個（本輪新增 11 個）、`i326_uboot_pty_daemon` 1 個。
- pytest 新節點：`tests/test_regression_bootloader_not_ready.py` 13 個。
- BC-37 的 8 個 case_ids 進 `coverage_map`。
- 三支釘值測試：`test_bc_real_five_bcs_registered`、`test_od99_real_universe_has_adjudicated_l1_or_python_nodes`、`test_stage2_contract_ids_have_locked_rust_coverage_not_stage1_python`。
- `f9-uboot-interrupt-not-ready` 進 `tests/acceptance/cases.yaml`。`test_regression_cases_match_registry` 目前因此紅；它不在豁免的三支內，請確認歸為登記項並依 revision 鏈前進。

**其他**
- `session_core.rs:11263` 的 `/// _bootloader_evidence` 註解留在 `converge_bootloader_stuck` 上方，位置錯了。
- SC-30 撤銷後改判 STUCK 的路徑不更新 `last_probe_at`，其他入口會更新。這與原本 `PROMPT_UNAVAILABLE` 的路徑一致，屬既有行為。
- `U-Boot> ` 的板子上，agent 的 interactive lease 會在每次 prompt 重畫時失效（DF-20 把 `U-Boot` 字樣當成重開機 banner；P8 實測）。這是既有行為，裁決 R5 在 issue 325 處理的是同一類問題。
- `handoff_stop` 兩支的環境前置紅燈、policy R-19／R-22 warn、`uart_bridge.rs` 的 `append_with_clock` 未使用警告：引用實作者回報，未實跑。
- 實機案例 `f9-uboot-interrupt-not-ready` 需要可重開的板子，沒有實機證據。

## 對裁決的異議（不計入結論）

- **U7「收到開機 banner 就重新開始確認」**：真的 reset 之後又被中斷在 `=> `，human 打到一半的命令停在行上時，quiet 期滿後一樣送出空 Enter。
  - 探針 P4（brcm）：STUCK 後注入 banner、`Hit any key to stop autoboot:  0 \r\n=> `、`nand erase.chip`，推進 260 秒，新增 TX 為 `\n` × 7。
  - 這符合 U7 字面，所以不列在 A。上面建議的第 2 點會一併把它變成零 TX，請一起裁決。
- **SC-30 的 `approval_conditions`**：條文仍寫「收斂結果與 Python P1 T20 被拒時相同（ATTACHED＋PROMPT_UNAVAILABLE）」。本輪實作在尾行是 bootloader 尾行時改判 `BOOTLOADER_STUCK`，只在 `compatibility_impact` 加了交叉引用。請裁決後把例外寫進 `approval_conditions`。
- **上輪兩項沿用，本輪沒有變化**：
  - brcm 出貨清單缺 `^U-Boot> $`，該畫面仍判 READY 並送出 `sh` 與 ready probe。
  - 動態偵測的 fallback passthrough 停在 `=> ` 時，30 秒後升 READY。

結論：需修正
