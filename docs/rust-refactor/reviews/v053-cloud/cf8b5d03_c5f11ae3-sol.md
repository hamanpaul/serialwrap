> **更正：codex 額度用完，本次實際審查者為 claude-fable-5-2**（2026-12-24 編排者依額度調派）

## A 前輪 finding 核對

無（本輪為第 1 輪，沒有前輪報告）。

## B 新發現

### 清單逐點結果

| 點 | 結果 |
|---|---|
| 0 登記不列 finding | 照辦。pytest 恰好紅指定的 3 支釘值測試，沒有多出其他契約測試失敗。待登記節點列在「既有碼待辦」。 |
| 1 登記文字與實作相符 | BC-44 相符。BC-43 的 `last_probe_at` 一句寫得比實作寬（-3），`last_tx_*` 一句有兩個未寫的例外（-4）。Python 端 7 個 `_mark_session_tx` 呼叫點、`last_probe_at` 唯一寫入點、探測結束才公開連線欄位，都與文字相符。「`vtty`／`console_count` 只在首次接上或 device release 後有差異」只由測試確認了熱插拔與 release 兩種；Rust 的 clear、登入失敗、IoError 是否保留 console 未逐一核對。 |
| 2 測試鎖定行為 | 做了 6 個突變，3 個在 bc43 測試檔內存活（-1、-2）。 |
| 3 BC-44 錯誤碼清單 | 完整。逐一讀過 `service.rs` 分派前閘門、`check_source`、core 的 `submit`、`admit_with_line_limit`、`route_inner`，沒有漏列的入列前拒絕。登錄表內重複的 `INVALID_COMPLETION_REGEX`／`expect_reboot` 檢查已先被 RPC 層擋下，走不到。 |

### 實跑命令與最後一行

Rust 測試在 `git archive c5f11ae3` 的匯出副本執行（`<CARGO_TARGET_DIR>/_src`，經 light-slot）；pytest 與契約檢查在原工作樹執行。原工作樹全程 `git status --porcelain` 為空。測試總時間約 6 分鐘，log 在 `<CARGO_TARGET_DIR>/_log/`。

| 命令 | 最後一行 |
|---|---|
| `cargo test -p sw-core --features test-fakes --test bc43_session_activity --test bc44_submit_reject_session` | `15 passed; 0 failed`、`7 passed; 0 failed` |
| `cargo test -p sw-daemon --features test-fakes --test bc44_submit_reject_session` | `11 passed; 0 failed` |
| `cargo test -p sw-cli --features test-fakes --test pending_exit` | `2 passed; 0 failed` |
| `cargo test -p sw-cli --features test-fakes --test skill_cmd --test emitted_codes` | `2 passed`、`15 passed` |
| `python3 -m pytest -q tests/test_contracts_catalog.py tests/test_rust_contract_coverage.py` | `3 failed, 230 passed, 2 warnings in 136.81s`（3 支皆為第 0 點指定者） |
| `python3 -m pytest -q tests/test_contracts_doc_errata.py tests/test_contracts_skill_section.py` | `24 passed in 2.28s` |
| `python3 -m pytest -q tests/test_skill_cmd.py tests/test_p1oc_docs.py` | `11 passed in 0.40s` |
| `python3 -m tools.contracts check` | `"findings":[],"ok":true` |
| `python3 tests/acceptance/regen_lock.py --check` | 兩項 `OK` |

本次 diff 沒有新增或修改 Python 測試檔。

### 突變表（只動匯出副本的 `crates/sw-core/src/session_core.rs`，每次跑完以 `cmp` 確認還原）

| 突變 | bc43／bc44 測試檔結果 |
|---|---|
| A `:1754` 加 `&& confirmed_bytes > 0` | 紅：`tx_refused_by_fence_with_zero_bytes_still_updates_last_tx`（14 passed, 1 failed） |
| B `:7385` 自動重探到 READY 不設 `last_probe_at` | **存活**（15 passed）。`sw-daemon` `dispatch::wp56_rpc_async_reboot_evidence_wait` 會紅 |
| C `:6543` 手動重探到 READY 不設 | **存活**（15 passed） |
| D `:6591` 手動重探 Failed 不設 | **存活**（15 passed） |
| C＋D 同時套用，另跑 `session_core_reprobe_p7`、`recover_p7`、`session_core_login`、`dispatch`、`session_rpc_p7` | **全綠**（13＋12＋29＋242＋12 passed） |
| E `:10121` reboot 恢復到 READY 不設 | 紅：`reboot_recovery_ready_updates_last_probe_at` |
| H `:4154` 只對 `CMD_TOO_LONG` 附 `session` | 紅：core `unregistered_queue_rejection_adds_session`；daemon `newline_…`、`queue_full_…` |

### Findings

**V053-c5f11ae-1 [Medium]** `crates/sw-core/tests/bc43_session_activity.rs:195`、`:213`（對應 `contracts/behavior_changes.yaml:941-942`）
- **問題**：BC-43 登記「登入與重探的結果」會更新 `last_probe_at`，`approval_conditions` 寫由 `manual_reprobe_result_updates_last_probe_at`、`auto_reprobe_result_updates_last_probe_at` 鎖定。這兩支都只餵 `LoginOutcome::NotReady`，手動重探得到 READY（`session_core.rs:6543`）與 Failed（`:6591`）沒有任何測試鎖住。
- **失敗情境**：`ATTACHED` 的 session 執行 `session attach`／`session recover` 成功回到 `READY`。把 `:6543` 的更新拿掉後 `last_probe_at` 停在舊值，但 bc43 15 支與上表另外 5 個測試檔全綠（突變 C、D）。實作者突變表 M06 寫「手動重探不設 → 對應測試轉紅」，只對 NotReady 分支成立。
- **修法**：在同檔加兩支，沿用 `manual_reprobe_…` 的前置，把結果換成 `LoginOutcome::Ready` 與 `LoginOutcome::Failed("LOGIN_FAILED".into())`，斷言 `last_probe_at == wall_iso_of(&h)` 且不等於重探前的值。我在匯出副本試過：基準 3 passed，套 C 只紅 Ready 那支，套 D 只紅 Failed 那支。新測試名補進 `approval_conditions` 與待登記清單。

**V053-c5f11ae-2 [Low]** `crates/sw-core/tests/bc43_session_activity.rs:213`
- **問題**：自動重探到 READY（`session_core.rs:7385`）在 bc43 檔內沒被鎖（突變 B 存活），目前只靠 `dispatch.rs` 的 `wp56_rpc_async_reboot_evidence_wait` 擋住，而 `approval_conditions` 沒列這支。
- **修法**：隨 -1 加一支自動重探餵 `LoginOutcome::Ready` 的測試（同樣試過，套 B 轉紅），或在 `approval_conditions` 補列 wp56 那支。

**V053-c5f11ae-3 [Low]** `contracts/behavior_changes.yaml:941`、`docs/serialwrap-spec.md:171`、`changelog.d/v053-bc43-44.md:8`
- **問題**：「登入與重探的結果」寫得比實作寬。下列重探結果不更新 `last_probe_at`：
  - 帳密未解析：`session_core.rs:6560-6566`、`:6689`、`:7255`、`:7397`
  - quiet 或開機證據等待擋下的手動重探：`:6668`
  - 自動重探被撤銷或例外：`:7368-7381`
  - 首次 attach 登入失敗、收斂到 `DETACHED`：`:6598`
- **情境**：`ATTACHED`、env 檔缺帳密時執行 `session recover`，`last_error` 變 `CREDENTIALS_UNRESOLVED`，`last_probe_at` 不變。
- **修法**：改成「登入或重探得到 READY、NotReady，或重探得到 Failed 時更新；帳密未解析、被 quiet 擋下、被撤銷的重探不更新」，三處同步。

**V053-c5f11ae-4 [Low]** `contracts/behavior_changes.yaml:941`、`contracts/rpc_schema.json:415`
- **問題**：「寫入執行緒每結算一個 TX 工作就更新」有兩個未寫的例外。帳本飽和時的拒絕（`tx_writer.rs:1761-1781`）不發 `UartTxCompleted`；epoch 與現行連線不符的回報被 `session_core.rs:1754` 丟棄。兩者都是送出前被擋下、寫出 0 byte 的情形，卻不更新。
- **修法**：補一句「帳本飽和的拒絕與舊連線的回報除外」。

**V053-c5f11ae-5 [Low]** 四個 commit 的訊息結尾
- **問題**：三行 trailer 之間有空行，`git log --format='%(trailers)'` 只認得最後一行 `Claude-Session`。`Co-authored-by: Copilot` 那一行在訊息本文裡有，但不被 git 當成 trailer。
- **修法**：之後的 commit 把三行放在同一段。已有的 commit 不必重寫。

## 既有碼待辦（不計入結論）

- **待登記節點**（`coverage_map`、L1 必要集合鎖、三支釘值測試，由編排者整合時處理）：
  - BC-43：`cargo:sw-core::bc43_session_activity::` 下 15 支，加上 -1、-2 補的新測試。
  - BC-44：`cargo:sw-core::bc44_submit_reject_session::` 7 支、`cargo:sw-daemon::bc44_submit_reject_session::` 11 支、`cargo:sw-cli::pending_exit::cmd_submit_rejection_with_session_keeps_exit_code_and_hint` 1 支。
  - 名稱與實作者回報的清單逐一相符。
- **三支釘值測試**目前為紅：`test_bc_real_five_bcs_registered`、`test_od99_real_universe_has_adjudicated_l1_or_python_nodes`、`test_stage2_contract_ids_have_locked_rust_coverage_not_stage1_python`。
- N-01 分析 5a（`device attach` 後 `ATTACHING` 期間 `last_error` 仍為 `RELEASED`）不在本項範圍，本輪沒有處理也沒有登記。

## 對裁決的異議（不計入結論）

無。

結論：需修正
