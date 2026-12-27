> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

| 審查點 | 結果 |
|---|---|
| Q1 | 控制佇列滿時，單筆 com0com 開啟要求能交付。但同埠、同世代的第二筆要求若在第一筆取用前到達，會使兩筆之間的 RX 從 console 消失。見 `V053-b359bb8-1`。 |
| Q2 | DUT 移除、close-all、release、異板改綁及 hub 重建的舊要求都有撤銷路徑。未設定 com0com 的 `AdoptBridge` 實測零喚醒。release 整合測試的最後一個等待條件仍可能空過，見 `V053-b359bb8-2`。 |
| Q3 | actor 寫入 critical 狀態後喚醒 hub，沒有等待開埠結果。本輪沒有新增執行緒或定時工作。 |
| Q4 | 內建與使用者 PTY 的滿佇列收養、關閉及保留案例均通過。`Out` 滿載時計數丟棄，`BindListener` 由開埠工作者重試，關閉與輸入屏障走 critical。 |
| Q5 | 兩片共用選集，匯總核對分片結果、缺片、漏跑與重複執行。`pytest-re2` 保留原名，release 的 `publish` 仍依賴匯總。每片預估 35 分鐘的驗收未達，見 `V053-b359bb8-3`。 |

**V053-b359bb8-1 [High]** `crates/sw-core/src/human_console/hub.rs:440` — 同埠重複開啟會跳過已入列的 console 輸出。固定順序為「hub 暫停 → 要求開 COM22 → RX `A` → 同埠同世代再次要求開啟 → RX `B` → 放行」。預期只開一次，console 收到 `AB`。依本輪程式，第二筆要求把 `rx_before` 更新到 `A` 之後，fan-out 因此略過 `A`，只顯示 `B`。同板 clear／recover 可再次交付 bridge，中間不必發生 release 或拔除。現有重複要求測試先等第一次開啟完成，沒有覆蓋兩筆同時待取的情形。修法是在 critical 鎖內比對埠、serial 世代與 close 世代，三者相同就保留第一筆待處理要求的 RX 界線，有變更才換新界線。以上述順序斷言開埠一次且輸出恰為 `AB`。這是靜態反例。[要求覆寫位置](crates/sw-core/src/human_console/hub.rs:440) · [RX 略過條件](crates/sw-core/src/human_console/hub.rs:1604) · [既有測試順序](crates/sw-core/tests/coverage/session_manager.rs:3348)

**V053-b359bb8-2 [Medium]** `crates/sw-daemon/tests/windows_console_native.rs:395` — release 整合測試可能在過期要求真正開埠前就通過。若移除 close 世代核對，讓 hub 在 `open_serial.take()` 後、呼叫 factory 前被切走，測試此時可以同時看到命令佇列空、`open_serial == None`、開埠紀錄仍只有第一次的 `COM22`。等斷言通過，hub 才錯開第二次。最後讀到的 `RELEASED` 是 actor 狀態，也無法證明 hub 已處理完。修法是在解除 stall 後向同一 hub 排入既有 `HubCmd::TestRun` 回條，有界等待回條後再檢查開埠紀錄。其他定向測試已涵蓋世代核對，這項缺口限於該支正式 RPC 路徑的回歸測試。[測試等待條件](crates/sw-daemon/tests/windows_console_native.rs:395) · [取走要求](crates/sw-core/src/human_console/hub.rs:1059) · [實際開埠](crates/sw-core/src/human_console/hub.rs:1440)

**V053-b359bb8-3 [Medium]** `.github/workflows/tests.yml:793` — 兩片無法在現行權重下同時滿足每片預估 ≤35 分鐘。以 HEAD 的 re2 選檔器及 Linux 權重重算，已有檔案權重的部分合計約 **71.4 分鐘**。另外四個未列權重的檔案實際收集到 267 個節點，按預設每支 1.11 秒計，總預估約 **76.3 分鐘**。即使完全均分，每片仍約 **38.2 分鐘**。現有 35 分鐘測試只讀另外三個分片 job，因此本次 pytest 全綠也不會攔下這個落差。修法是保留兩片，以可追溯到 commit 的 re2 實測產生專用權重，讓分片與匯總使用同一份權重，並把 re2 納入 35 分鐘測試。若實測權重合計仍超過 70 分鐘，須由編排者裁決片數或上限。[CI 分片](.github/workflows/tests.yml:793) · [release 分片](.github/workflows/release.yml:348) · [現行預算測試](tests/test_ci_shards.py:881)

### 實跑命令與最後一行

下表 `L` 代表 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，`P` 代表 `python3 -m pytest -p no:cacheprovider -q`。各列依序執行，Cargo 使用指定的 `CARGO_TARGET_DIR`。

| 命令 | 最後一行 |
|---|---|
| `L P tests/test_ci_shards.py tests/test_ci_concurrency.py` | `112 passed in 19.50s` |
| `L P tests/test_rust_ci_workflow.py tests/test_gate_pytest_argv_alignment.py` | `208 passed in 7.23s` |
| `L P tests/test_bdd_pilot_tools.py::test_committed_features_match_yaml tests/test_p7_goldens_fresh.py::test_goldens_exist_and_are_fresh` | `2 passed in 5.84s` |
| `L P tests/test_resource_report.py::test_workflow_ci_l1_gates tests/test_release_rc_workflow.py -k 'workflow_ci_l1_gates or rc_tag_does_not_enter_any_build_or_fallback_job or g3_v053_formal_tag_without_rc_fails_and_blocks_all_release_jobs or g3_v053_valid_rc_promotion_path_still_runs_and_skips_legacy_jobs or g3_v052_without_rc_preserves_legacy_fallback'` | `5 passed, 43 deselected in 1.50s` |
| `L cargo test --locked -p sw-core --lib --features test-fakes -- com0com` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 316 filtered out; finished in 0.18s` |
| `L cargo test --locked -p sw-core --lib --features test-fakes -- pty_adoption` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 319 filtered out; finished in 0.09s` |
| `L cargo test --locked -p sw-core --features test-fakes --test i393_com0com_keep` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s` |
| `L cargo test --locked -p sw-daemon --features test-fakes --test windows_console_native -- recover_queued_com0com_open_is_discarded_after_release` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 8 filtered out; finished in 0.75s` |
| `L P --collect-only tests/test_ci_concurrency.py tests/test_bdd_pilot_tools.py` | `19 tests collected in 0.13s` |
| `L P --collect-only tests/test_bench_v053_reference.py tests/test_rust_coverage_v053.py` | `248 tests collected in 0.32s` |
| `L P tests/test_bdd_pilot_tools.py tests/test_p7_goldens_fresh.py` | `11 passed in 4.78s` |
| `L cargo test --locked -p sw-core --features test-fakes --test console_hub -- com0com_open_failure_logs_and_continues` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 45 filtered out; finished in 0.01s` |

本輪修改的九個 Python 測試檔中，八個已實跑。`tests/test_release_workflow.py` 受 T1 brief 點名禁止實跑，僅靜態核對其變更節點 `test_workflow_dispatch_backfills_existing_tag_without_republishing_other_artifacts`。Rust 結果來自 Linux 的 `test-fakes`，未取得原生 Windows COM 或本分支 GitHub Actions 實跑證據。

已逐筆核對 `440880070`、`b359bb8c0`，區間內無 merge commit，結束時工作樹乾淨。兩個指定 pi API 均回覆額度不足；本次執行紀錄顯示由 Codex 訂閱的 `gpt-6.2-astra` 完成審查。

## 既有碼待辦（不計入結論）

hub 不存在或已結束時，`ConsoleAdopt` 會記錄失敗並排入 detach，但 actor 仍可送出先前建立的 `ok:true` 回覆，讓呼叫者拿到已失效的 PTY 路徑。這條失敗路徑在起點就存在。[失敗處理](crates/sw-core/src/session_manager.rs:8450) · [attach 回覆](crates/sw-core/src/session_core/console.rs:2200)

## 對裁決的異議（不計入結論）

無。

結論：需修正