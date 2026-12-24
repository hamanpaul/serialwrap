> **更正：codex 額度用完，本次實際審查者為 claude-fable-5-2**（2026-12-24 編排者依額度調派）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-c5f11ae-1 | Medium | 已修 `fcddfd5d`（登記補列 `f6db124e`） | 0 | 新增 `manual_reprobe_ready_result_updates_last_probe_at`、`manual_reprobe_failed_result_updates_last_probe_at`。我自行重做突變：拿掉 `session_core.rs:6543` 只紅 Ready 那支，拿掉 `:6591` 只紅 Failed 那支（各 16 passed, 1 failed）。失敗點都是 `last_probe_at` 的相等斷言，值停在重探前。 |
| V053-c5f11ae-2 | Low | 未修 | 1 | 拿掉 `:7385`（自動重探到 READY）後 bc43 仍 17 passed。`approval_conditions` 也沒補列 `wp56_rpc_async_reboot_evidence_wait`。 |
| V053-c5f11ae-3 | Low | 未修 | 1 | `compatibility_impact`、`docs/serialwrap-spec.md`、`changelog.d/v053-bc43-44.md` 的「登入與重探的結果」本輪沒動，仍比實作寬。 |
| V053-c5f11ae-4 | Low | 未修 | 1 | `last_tx_*` 的兩個例外（帳本飽和的拒絕、舊連線的回報）仍未寫進登記與 `rpc_schema.json`。 |
| V053-c5f11ae-5 | Low | 未修 | 1 | 本輪兩個 commit 的三行 trailer 之間仍有空行，`git log --format='%(trailers:only)'` 只認得 `Claude-Session`。實作者說明這是照「各自一個 `-m`」的指示，由編排者決定指示要不要改。 |

## B 新發現

### 清單逐點結果

| 點 | 結果 |
|---|---|
| 0 登記不列 finding | 照辦。pytest 仍恰好紅指定的 3 支，nodeid 與前輪 log 逐一相同，沒有多出別的失敗。 |
| 1 登記文字與實作相符 | 本輪只改 BC-43 `approval_conditions` 一行，補兩個測試名。列出的 17 個名稱與測試檔的 17 個 `#[test] fn` 一一對應，無重複、無缺漏。`compatibility_impact`、BC-44、schema、spec、SKILL 都沒動，沿用前輪結果（即上表 -3、-4）。這份清單在 repo 內只有 yaml 一處，沒有其他文件要同步。 |
| 2 測試鎖定行為 | 做了 3 個突變，C、D 被新測試精準擋下，B 存活（即 -2）。新測試在送出重探與收到結果之間又推進 60 秒，所以鎖住的是「收到結果時更新」。 |
| 3 BC-44 錯誤碼清單 | 本輪未變更，沿用前輪「完整」的結果。 |

### 實跑命令與最後一行

Rust 測試在匯出副本 `<CARGO_TARGET_DIR>/_src` 經 light-slot 執行。副本先以 `git show f6db124e:<path>` 覆寫本輪改動的兩個檔，再對 `git ls-tree -r f6db124e` 的 3024 個檔逐一比對 blob 雜湊，全部相符。pytest 與契約檢查在原工作樹執行，全程 `git status --porcelain` 為空。log 在 `<CARGO_TARGET_DIR>/_log/`（`r2-*`、`mut-r2-*`）。

| 命令 | 最後一行 |
|---|---|
| `cargo test -p sw-core --features test-fakes --no-fail-fast --test bc43_session_activity` | `17 passed; 0 failed` |
| `python3 -m tools.contracts check` | `"findings":[],"ok":true`（rc=0） |
| `python3 tests/acceptance/regen_lock.py --check` | 兩項 `OK`（rc=0） |
| `python3 -m pytest -q tests/test_contracts_catalog.py tests/test_rust_contract_coverage.py` | `3 failed, 230 passed, 2 warnings in 123.01s`（3 支皆為第 0 點指定者） |

本輪 diff 沒有新增或修改 Python 測試檔。sw-daemon、sw-cli 的測試與 `policy_check` 本輪沒跑：前者的程式這輪沒動，後者只有實作者回報的 rc=0。

### 突變表

只動匯出副本的 `crates/sw-core/src/session_core.rs`，每次跑完以 `cmp` 確認還原。每個突變都跑 `bc43_session_activity` 與 `bc44_submit_reject_session` 兩個測試檔。

| 突變 | 結果 |
|---|---|
| C `:6543` 手動重探到 READY 不設 `last_probe_at` | 紅：只有 `manual_reprobe_ready_result_updates_last_probe_at`（16 passed, 1 failed；bc44 7 passed） |
| D `:6591` 手動重探 Failed 不設 | 紅：只有 `manual_reprobe_failed_result_updates_last_probe_at`（16 passed, 1 failed；bc44 7 passed） |
| B `:7385` 自動重探到 READY 不設 | 存活（17 passed；bc44 7 passed） |

### Findings

NO FINDINGS

## 既有碼待辦（不計入結論）

- **待登記節點**（`coverage_map`、L1 必要集合鎖、三支釘值測試，由編排者整合時處理）：
  - BC-43：`cargo:sw-core::bc43_session_activity::` 下 17 支，比前輪多上述兩支。
  - BC-44：不變，共 19 支（sw-core 7、sw-daemon 11、sw-cli `pending_exit::cmd_submit_rejection_with_session_keeps_exit_code_and_hint` 1）。
- **三支釘值測試**仍為紅：`test_bc_real_five_bcs_registered`、`test_od99_real_universe_has_adjudicated_l1_or_python_nodes`、`test_stage2_contract_ids_have_locked_rust_coverage_not_stage1_python`。
- **revision 撞號**：本分支把 `behavior_changes.yaml` 由 66 前進到 67，而 `origin/main`（`33647bb2`）現在也是 67，合併時要重排。
- 未修的 Low -2、-3、-4、-5 留給 low-backlog。
- N-01 分析 5a（`device attach` 後 `ATTACHING` 期間 `last_error` 仍為 `RELEASED`）不在本項範圍，本輪沒有處理也沒有登記。

## 對裁決的異議（不計入結論）

無。

結論：可放行
