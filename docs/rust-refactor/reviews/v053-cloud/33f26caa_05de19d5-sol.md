> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。

## B 新發現

審查範圍為 `33f26caa..05de19d5` 的六個 commit，已逐一核對；沒有 merge commit。未修改檔案，結束時工作樹乾淨。

| 清單 | 核對結果 |
|---|---|
| 0．登記排除 | 遵照裁決。三支 Python 失敗均為指定排除項，沒有其他契約測試失敗。 |
| 1．384 情況表與反例 | 27 格矩陣、3 格 CloseBlocked-only、4 格無在途操作、4 格在途守門、8 格交錯案例，共 46 格通過。已核對連續改指、期限／結果兩種順序、release 交錯及關機。另自行推演在途開埠期間關機，未找到提前完成路徑；額外實測未完成。 |
| 2．提前收斂／雙開埠 | 未找到本輪新增反例。明確開埠標記保留至終態；落盤中的 attach 與外部保管亦納入等待，退休 handle 仍阻擋重開。 |
| 3．recover 後永久不重探 | 未發現。抑制要求 `side_ops` 與 Recover `pending_ops` 同時存在；完成、停止等出口會解除條件。恢復重探測試通過。 |
| 4．指定驗收 | sw-core、sw-daemon、Windows 交叉檢查及驗證器已實跑。**sticky 同一行程 30 次未完成**：補充命令持續排隊，達本次 60 分鐘上限後終止，退出碼 143，最後一行 `Terminated`。不能以套件中的單次通過替代。 |

實際命令如下，均透過 `~/b-log/rust-refactor/exec/v053/bin/heavy-slot serialwrap-v053 nice -n 10` 循序執行，使用指定的 `CARGO_TARGET_DIR`：

```bash
cargo test --locked -p sw-core --features test-fakes \
  --test i384_rebound_convergence --test i353_recover_reprobe \
  --test self_test_deadline_recheck --test session_manager \
  --test session_core --test custody --test reprobe \
  --test session_core_reprobe_p7 --test lease_selftest \
  --test drain_release --test drain_release_e2e -- --test-threads=1

cargo test --locked -p sw-daemon --all-features \
  --test dispatch --test self_test_safety \
  --test reattach_retry_rpc --test session_rpc_p7 -- --test-threads=1

cargo check --locked --target x86_64-pc-windows-gnu \
  -p sw-core -p sw-daemon --all-features

python3 -m tools.contracts check
python3 -m policy_check --repo .

python3 -m pytest -q -p no:cacheprovider \
  tests/test_contracts_catalog.py \
  tests/test_rust_contract_coverage.py \
  tests/test_contracts_validate.py
```

各 Rust target 的最後結果行：

```text
custody:
test result: ok. 76 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 56.10s
drain_release:
test result: ok. 221 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.99s
drain_release_e2e:
test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 8.83s
i353_recover_reprobe:
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.06s
i384_rebound_convergence:
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.34s
lease_selftest:
test result: ok. 34 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 41.59s
reprobe:
test result: ok. 19 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.31s
self_test_deadline_recheck:
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.08s
session_core:
test result: ok. 90 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.88s
session_core_reprobe_p7:
test result: ok. 29 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.48s
session_manager:
test result: ok. 152 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 99.23s
dispatch:
test result: ok. 242 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 288.34s
reattach_retry_rpc:
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.26s
self_test_safety:
test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.76s
session_rpc_p7:
test result: ok. 12 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.99s
```

其他結果：

- Windows check：rc=0；最後一行 `Finished `dev` profile [unoptimized + debuginfo] target(s) in 8.58s`。這是交叉編譯證據，非 Windows 原生實跑。
- contracts：rc=0，最後一行 JSON 為 `ok:true`、`findings:[]`。
- policy_check：rc=0，25 pass／0 fail／2 warn，警告為 R-19、R-22；本次未提供 PR context，不代表 PR checklist 已驗證。
- pytest 最後一行：`3 failed, 292 passed, 2 warnings in 146.45s (0:02:26)`。

**NO FINDINGS。** 依指定的 finding 判準不擋放行，但上述 sticky 重複驗收仍缺證據。

## 既有碼待辦（不計入結論）

1. 編排者整合登記：
   - `i384_rebound_convergence.rs` 的五個測試節點。
   - `i353_ready_recover_in_flight_suppresses_auto_reprobe_then_resumes`。
   - self-test 的兩個新增節點。
   - BC-40／41／42 的 coverage_map、L1 必要集合與 case_ids；完整清單見 [behavior_changes.yaml](contracts/behavior_changes.yaml:914)。
   - 三支目前失敗的釘值測試：`test_bc_real_five_bcs_registered`、`test_od99_real_universe_has_adjudicated_l1_or_python_nodes`、`test_stage2_contract_ids_have_locked_rust_coverage_not_stage1_python`。

2. self-test 尚有既有入口窗口：[uart_bridge.rs:8525](crates/sw-core/src/uart_bridge.rs:8525) 在建立 deadline 後再次讀時鐘，可能直接回 `TimedOut`。例如正 timeout 為 2 秒，第一次讀時鐘後執行緒停頓，回應於第 1 秒進視窗、第 2.001 秒恢復，仍未補判視窗。此早退在 `33f26caa` 已存在，本次僅靜態確認，額外重現未執行，不列新 finding。

## 對裁決的異議（不計入結論）

無。

結論：可放行