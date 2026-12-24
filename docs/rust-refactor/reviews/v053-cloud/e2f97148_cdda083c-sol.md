> 審查者：claude-fable-5-2（codex 額度用完期間代理，2026-12-24 編排者依額度調派）

## A 前輪 finding 核對

無（第 1 輪，沒有前輪報告）。

## B 新發現

### 審查清單逐點結果

| 點 | 結果 |
|---|---|
| 0 登記 | 不列 finding，待登記清單見「既有碼待辦」。 |
| 1 U1～U8 與反例 | U1～U4、U6、U8 通過。U7 有 1 項 High（V053-cdda083-1），U5 的 READY 再確認入口有 1 項 Medium（V053-cdda083-2）。四種反例（prompt 後接 log、`=>` 在 MOTD／檔名、自訂清單與 shell prompt 重疊、半行）的既有測試都綠，讀碼沒有發現其他問題。 |
| 2 正常 shell 不被誤判 | 通過。`i326_normal_shell_tails_still_ready`（brcm 7、op3 6、prpl 5 個尾行）與 `i326_others_template_tails_unchanged` 實跑綠。動態偵測用的聯集只有四個整行錨定樣式（`^=> $`、`^U-Boot> $`、`^CFE> $`、`^BCM\d+>> $`），逐一對各 profile 的正常尾行（含補一格空白的半行）都不命中；這部分是靜態推論，沒有另外實跑。 |
| 3 U7 後正常開機回 READY | 通過。`i326_u7_normal_prompt_tail_restarts_confirmation` 與 `i326_u7_boot_banner_restarts_confirmation` 實跑綠。 |
| 4 實跑 | 全部在 HEAD `cdda083c`、工作樹乾淨下執行，結果見下表。 |

| 項目 | 命令（節錄） | 最後一行 |
|---|---|---|
| 驗收 2（sw-core） | `heavy-slot … cargo test -p sw-core --features test-fakes --test i326_bootloader_login --test i326_bootloader_session --test login_fsm_full --test login_quiet --test i361_login_prompt_under_log --test i356_login_wait_cleaned --test session_core_login --test session_core_login_exc_p7 --test session_core_login_retention --test reprobe --test session_core_reprobe_p7 --test recover_p7 --test rescue --test i353_recover_reprobe --no-fail-fast` | 14 個 target、280 passed、0 failed（與回報相同） |
| 被改 fixture 的 `command_exec` | `heavy-slot … cargo test -p sw-core --features test-fakes --test command_exec` | `test result: ok. 564 passed; 0 failed` |
| i326 兩檔，`actor=100`／`reader=100` | `SERIALWRAP_TEST_SETTLE_DELAY_MS=… light-slot cargo test -p sw-core … --test i326_bootloader_login --test i326_bootloader_session` | 各 30 passed、0 failed |
| 驗收 3（sw-daemon） | `heavy-slot … cargo test -p sw-daemon --all-features --test i326_uboot_pty_daemon --test dispatch --test i361_busy_reprobe_e2e --no-fail-fast` | 253 passed、0 failed |
| daemon i326，兩種延遲 | `light-slot cargo test -p sw-daemon --all-features --test i326_uboot_pty_daemon` | 各 `1 passed; 0 failed` |
| Windows check | `heavy-slot … cargo check --locked --target x86_64-pc-windows-gnu -p sw-core -p sw-daemon --all-features` | `Finished dev profile`，rc=0 |
| 契約 | `python3 -m tools.contracts check` | `{"findings":[],"ok":true,…}`，rc=0 |
| policy | `python3 -m policy_check --repo .` | rc=0；R-19、R-22 為 warn |
| 錯誤碼 | `python3 scripts/rust/gen_error_codes.py --check` | `gen_error_codes --check: OK` |
| 新增 Python 測試檔 | `light-slot python3 -m pytest -q tests/test_regression_bootloader_not_ready.py` | `13 passed in 0.20s` |
| registry 測試 | `light-slot python3 -m pytest -q tests/test_acceptance_cases.py::test_regression_cases_match_registry` | `1 failed`，唯一差異是 `f9-uboot-interrupt-not-ready` 未登記 |

沒有實跑、引用實作者回報的項目：
- 1169b84c 的紅燈（把 cdda083c 的修正拿掉後轉紅）；我只讀碼確認斷言對應到修正行。
- E01～E21 的改壞驗證。
- `handoff_stop` 兩支既有紅燈。
- `regression/tests` 下的 `cwd_restore_check.py`（實作者回報 2 passed；驗收第 4 項的這一小項我沒有另跑，只跑了新案例自己的 `tests/test_regression_bootloader_not_ready.py`）。

既有測試被改的四處都只動 setup 或依 brief 改期望，斷言沒有削弱，nodeid 不變。

### V053-cdda083-1 [High] `crates/sw-core/src/session_core.rs:7899-7907`、`:8365-8402` — U7 解除 STUCK 之後，重新確認在送第一個 TX 前沒有再看尾行，空 Enter 被打進仍停在 bootloader 的板子

**成因**
- `on_rx` 的 U7 區塊在「quiet 被 arm」或 `normal_prompt_tail()` 成立時，把 `BOOTLOADER_STUCK` 改成 `PROMPT_UNAVAILABLE` 並重置重探。
- 之後 `reprobe_tick` 的 `Probe` 分支對 `ATTACHED` 不檢查 bootloader 尾行（`target_still_valid` 只在 `READY` 檢查），直接 `start_auto_reprobe`，`probe_prompt` 先送 `\n` 才判斷。
- 解除條件在板子仍在 U-Boot 時就會成立：
  - brcm 的 `prompt_regex` 會命中輸出中途的行，例如 tftp 進度第二行的 `\t #`、以 `>` 結尾的用法行。
  - banner 判斷是子字串 `U-Boot`，所以 `U-Boot> ` prompt 重畫、`printenv` 的 `ver=U-Boot …` 都會 arm quiet。

**實測**（探針放在 `git archive cdda083c` 的複本，ActorRig、FakeClock；前置都是 attach 後已 `BOOTLOADER_STUCK`，假板對空 Enter 回 prompt；探針原始碼與 log 在 `/tmp/sw.3KyV4v/logs/`）

| 探針 | 注入的 RX（STUCK 之後） | 之後推進 | 實際新增 TX |
|---|---|---|---|
| B（brcm，`=> `） | `tftpboot …\r\nLoading: ###…#\r\n\t #`，再 `########\r\n…Bytes transferred = …\r\n=> ` | 70 s | `["\n"]` |
| E（brcm，`=> `） | `help gpio\r\n…gpio <input\|set\|clear\|toggle> <pin>\r\n`，再 `    - …\r\n=> ` | 70 s | `["\n"]` |
| C（prpl 清單，`U-Boot> `） | `\r\nU-Boot> `（human 按一次 Enter 的 prompt 重畫） | 260 s | `["\n"]` |
| A（brcm，`=> `） | `printenv ver\r\nver=U-Boot 2024.04 (…)\r\n=> ` | 260 s | `["\n"]` |

- 四格最後都回到 `ATTACHED`＋`BOOTLOADER_STUCK`，但中間多送了一個空 Enter。
- 預期（U7）：板子仍在 bootloader，零 TX。U-Boot 的空 Enter 會重複上一個命令（例如再跑一次 `tftpboot`，或重跑 `nand write`、`sf erase`）。
- 基準對照：探針 C 在 `e2f97148` 上新增 TX 為 `[]`，在 `cdda083c` 上為 `["\n"]`。Python 基線遇 banner 只 arm quiet，STUCK 與重探耗盡都不動（`sw_core/session_manager.py:4534`）。A、B、E 在基準上到不了前置，沒有對照實跑；U7 區塊是本輪新增的唯一自動重置點，這三格的回歸是由程式推論。
- 實際使用時 human 最後一次按鍵後 60 秒內不會重探（`human_active`），之後就會送出；agent 以 `interactive-open --allow-attached` 操作時沒有這 60 秒。

**測試缺口**：`i326_u7_no_auto_reprobe_while_stuck`（`crates/sw-core/tests/i326_bootloader_session.rs:386`）只注入一整塊、以 `=> ` 結尾的輸出，沒有涵蓋 chunk 落在輸出中途，也沒有涵蓋含 `U-Boot` 字樣的輸出。

**確切修法**（要落在送 TX 的時點；只收緊解除條件擋不住 B、E，因為解除當下尾行確實像 prompt）
1. U7 區塊解除時記一個旗標（例如 `stuck_released`）；READY、換 bridge、手動 attach／recover 時清除。
2. `reprobe_tick` 的 `Some(ReprobeAction::Probe)` 分支，在 `start_auto_reprobe` 之前加：`state == Attached` 且旗標為真且 `self.bootloader_evidence().is_some()` 時，`busy_reprobe.cancel_planned()`、`reprobe.inflight = false`、`converge_bootloader_stuck(now)`，回傳空 effects。寫法比照同分支既有的 READY 處理。
3. 補紅燈測試：上表四格各一支，斷言新增 TX 為空；另加 chunk 切在 `\t #` 與 `<pin>\r\n` 的案例。
- 用旗標限縮是為了不改動「從未 STUCK 的 `PROMPT_UNAVAILABLE` 第一次重探先送 `\n`」的既有行為，`i326_u5_auto_reprobe_bootloader_stuck` 不受影響。
- 這個修法是設計建議，沒有實作驗證。
- 真的重開後又被中斷在 `=> `（探針 D，同樣多一個 `\n`）是 U7 字面允許的重新確認，不列為違規；同一修法會一併變成零 TX。

### V053-cdda083-2 [Medium] `crates/sw-core/src/session_core.rs:8622-8626`、`:8391-8398` — READY 再確認以期限結束時，尾行是 bootloader 尾行仍維持 READY（U5 第四個入口沒有收斂到同一出口）

**成因**：收斂只寫在 `reprobe_tick` 的 `!valid` 分支。再確認若先被 tick 的 `expire_reconfirm`（`:8152`→`:8622`）或 `prepare_with_busy` 的 `q.expire`（`reprobe.rs:211`）以期限翻成 failed，就走不到那個分支。

**實測**（探針 F，brcm profile）
- 輸入：READY 後注入 banner 與 `Hit any key to stop autoboot:  0 \r\n=> `，之後每 2 秒注入一次 `\r\n=> `（RX 一直不滿 3 秒靜默）到 banner 後 310 秒，再靜默 120 秒。
- 預期（U5）：`ATTACHED`、`last_error=BOOTLOADER_STUCK`。
- 實際：`state=READY`、`last_error=None`、`ready_reconfirm_pending=false`、`ready_reconfirm_failed=true`，新增 TX 為空。
- 影響有限：agent 的 submit 被 `READY_UNCONFIRMED` 擋下、零 TX（`quiet_gate.rs:395`、`session_core.rs:4629`），錯的只有 state 與 `last_error`。
- human 持續在 U-Boot 打字（`human_active`）應該會走到同一條路，這是推論，沒有實跑。

**確切修法**：把「READY 且 quiet 由未失敗翻成 failed 且 `bootloader_evidence()` 有值 → `converge_bootloader_stuck`」做成一個 helper，在 session_core 內所有翻轉點呼叫：
- `expire_reconfirm`（`:8622`，涵蓋 tick 與 submit 入口）
- `reprobe_tick` 的兩處 `!was_failed && self.quiet.failed`（`:8300`、`:8385`）
- `finish_auto_reprobe_with_match`（`:8616`）
- execute 層的 `execute_gate_reject` 呼叫端

並補一支以期限結束的紅燈測試（探針 F 的輸入即可）。

### V053-cdda083-3 [Low] `docs/rust-refactor/reviews/r2f2d4-case-map.md` — BC-22 列 125、126 仍描述舊 fixture

`command_exec.rs` 這兩列已改成明確宣告 `bootloader_prompts: ['^CFE> $']`，對照表沒有同步。更新該兩列的說明即可。

## 既有碼待辦（不計入結論）

**待登記（編排者整合時處理）**
- Rust 新節點：`i326_bootloader_login` 15 個、`i326_bootloader_session` 15 個、`i326_uboot_pty_daemon` 1 個。
- pytest 新節點：`tests/test_regression_bootloader_not_ready.py` 13 個。
- BC-37 的 8 個 case_ids 進 `coverage_map`。
- 三支釘值測試：`test_bc_real_five_bcs_registered`、`test_od99_real_universe_has_adjudicated_l1_or_python_nodes`、`test_stage2_contract_ids_have_locked_rust_coverage_not_stage1_python`。
- `tests/test_acceptance_cases.py::test_regression_cases_match_registry` 目前紅。它**不在豁免的三支內**；我實跑確認唯一差異是 `f9-uboot-interrupt-not-ready` 還沒進 `tests/acceptance/cases.yaml`（brief 禁止本項修改該檔）。請編排者確認歸為登記項，並依 revision 鏈前進。

**其他**
- `handoff_stop` 兩支在一般 target 的既有環境前置紅燈、`uart_bridge.rs` 的 `append_with_clock` 未使用警告：引用實作者回報，未實跑。
- 實機案例 `f9-uboot-interrupt-not-ready` 需要可重開的板子，沒有實機證據。
- banner 判斷用子字串 `U-Boot`（Python 基線相同），所以 `U-Boot> ` prompt 每次重畫都會重新 arm 180 秒 quiet。它是 V053-cdda083-1 的觸發來源之一，本身是既有行為。

## 對裁決的異議（不計入結論）

- **出貨清單缺項（實作者 SPEC-GAPS 第 1 項）**：brcm-template 的 `bootloader_prompts` 沒有 `^U-Boot> $`，而且已設定清單就不再用內建清單。
  - 失敗情境：brcm 板停在 `U-Boot> `，brcm 的 `prompt_regex` 命中 → 判 READY，並送出 `\n`、`sh`、`echo __READY__…`。這正是 issue 326 要防的情況。
  - `i326_screen_outside_profile_list_follows_profile` 目前把這個結果鎖成期望值。
  - 建議：出貨清單補上，或把規則改成「profile 清單與內建清單取聯集」。
- **動態偵測的 fallback passthrough（SPEC-GAPS 第 8 項）**：板子在 daemon 啟動時停在 `=> `，依 U4＋U8 會落到 `others-template`，30 秒無 RX 後升 READY 並清掉 `BOOTLOADER_STUCK`，之後 agent 命令會直接打進 U-Boot。這符合 U8 字面，但請確認是否為預期。

結論：需修正
