> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-6e755ae-1 | High | 未修 | 2 | 原反例的回歸測試已通過，但寫入後仍可能把外部改寫的戳記登記為有效索引世代，詳見下述情境。 |
| V053-6e755ae-2 | High | 已修 `0c3fea79`、`edb2ad8d` | 0 | 恢復原測試名稱及四處 `bytes == 0` 斷言，本輪實跑通過；coverage 映射也已改回原名。 |
| V053-6e755ae-3 | Medium | 未修 | 2 | 現行 coverage 與 L1 鎖的唯讀比對仍得到 `BC36_UNLOCKED 8`。本輪未修改 `tests/acceptance/`，沒有裁決豁免。 |

未修輪數包含首次提出輪。

**第 1 項仍未修的具體情境（靜態推導，未完成獨立反例實跑）：**

位置：[read.rs:1196](crates/sw-core/src/wal/read.rs:1196)，呼叫端 [wal.rs:1651](crates/sw-core/src/wal.rs:1651)。

1. 預置 seq `10000～10999`，建立索引，再正常 append 一筆。
2. 下一筆 append 已寫入，但尚未取得寫入後戳記時，外部同 inode 等長改寫第二列：`10001 → 99999`；保留第一列、索引列與尾端。
3. 恢復寫入流程。`add_written` 只檢查新戳記的長度等於預期，便保存**改寫後的戳記**，沒有驗證舊前綴。
4. 之後查詢 `from_seq=10800, limit=2`：整檔參考結果應為 `[99999,10801]`；索引路徑仍會跳過改寫列，得到 `[10801,10802]`。

這個窗口**不需要時間戳碰撞**；即使每次改寫都產生不同戳記，也會接受錯誤世代。現有新增測試將外部改寫安排在 append **之前**，未涵蓋此順序。

修法：不能把「寫入後長度正確」當作前綴未變的證明。無法確認前綴時須使索引失效並退回掃描／重建，另以既有 `pause_after_next_write` 加入上述交握回歸案例。

## B 新發現

已查閱 `6e755aec..30dad308` 的全部 6 個提交：`0c3fea79`、`7ed7fb60`、`edb2ad8d`、`b23275e3`、`b74dd2a0`、`30dad308`；沒有 merge commit。HEAD 為 `30dad3082658cec388303059a14d5dd1ac570b55`，結束時工作樹乾淨，未修改檔案。

| 審查清單 | 結果 |
|---|---|
| 1. 邊界及至少 2,000 組隨機比對 | 新種子 **24540001～24542000** 的 2,000 組內容、2,000 組事件序列及 50,000 組分類器比對通過；不能宣稱涵蓋所有並行窗口。 |
| 2. 索引生命週期與漏列 | 既有輪替、reset、重建、替換、半列及本輪新增回歸測試通過；上述寫入後戳記窗口仍未封閉。 |
| 3. 讀取鎖及寫入延遲 | 原有兩支 W7 測試通過，靜態核對未見查詢 I/O 持寫入鎖；但起始長度有新缺陷，見下項。寫入延遲不能判為沒有變差。 |
| 4. Windows 位移讀取 | 靜態核對未發現共用模式或開檔錯誤映射的新缺陷；本輪交叉編譯未執行，沒有原生證據。 |
| 5. 驗收第 2～4 項 | **未完整完成**。heavy-slot 長時間排隊，接近 60 分鐘上限後取消自己的等待行程；沒有留下測試行程。 |

所有已送出的 Cargo 命令使用指定 `CARGO_TARGET_DIR`、`CARGO_INCREMENTAL=0`、`CARGO_BUILD_JOBS=6`，經指定的 `heavy-slot serialwrap-v053 nice -n 10` 執行。

| 實際命令／檢查 | 最後結果 |
|---|---|
| `SW_WAL_EQ_SEEDS=2000 SW_WAL_EQ_SEED_BASE=24540001 cargo test --locked -p sw-core --features test-fakes --lib wal` | `test result: ok. 20 passed; 0 failed; 0 ignored; 0 measured; 109 filtered out; finished in 487.91s` |
| 同種子設定，`cargo test --locked -p sw-core --features test-fakes --lib i272_equivalence_generated_contents_match_052` | 已送入 heavy-slot，但一直未取得名額；取消等待後 exit 137，**不是測試失敗**。該案例已在上一命令通過。 |
| 現行 `coverage_map.yaml` 與 `l1_required.lock.json` 唯讀比對 | `BC36_UNLOCKED 8`；不是 pytest gate 的替代證據。 |

以下命令尚未執行，沒有結果行：

- `cargo test --locked -p sw-core --features test-fakes --test wal_writer --test session_core`
- `cargo test --locked -p sw-pal --features test-fakes --test fs_lock --test fs_ops_p7 --test fs_read --test wal_fs`
- `cargo test --locked -p sw-pal --features test-fakes --lib wal`
- `cargo test --locked -p sw-daemon --all-features --test dispatch`
- `cargo check --locked --target x86_64-pc-windows-gnu -p sw-core -p sw-daemon --all-features`
- `python3 -m pytest -q -p no:cacheprovider tests/test_rust_contract_coverage.py -k test_stage2_contract_ids_have_locked_rust_coverage_not_stage1_python`
- `python3 -m tools.contracts check`
- `python3 -m policy_check --repo .`
- `python3 tests/acceptance/regen_lock.py --check --base origin/main`

本輪 diff 沒有新增或修改 Python 測試檔。兩個額外同步反例亦未執行，不宣稱已實測重現。

寫入延遲方面，已核對實作者的[原始量測記錄](/tmp/sw.GyTWC1/logs/r2_bench_append4.txt)：p50 中位數由 13,535 ns 增為 14,167 ns，約 **+4.7%**。這是沿用證據，本輪沒有重新量測。

### V053-30dad30-1 [High] 查詢重試會擴大起始快照，納入查詢開始後追加的列

位置：[read.rs:1363](crates/sw-core/src/wal/read.rs:1363)。引入於 `edb2ad8d`。

**具體情境（靜態推導）：**

1. WAL 為 seq `10000～10999`。
2. `tail_raw_with_meta(Some(10999), None, 2)` 第一次取得戳記及長度。
3. 在取得索引快照前，寫入端完成 append `11000`，並更新索引。
4. `recorded.len > stamp.len` 成立；程式重新取得戳記，將 `stamp.len` 擴大為追加後長度。

依 W7，這次查詢應回 **空列、`truncated=false`**；目前路徑會包含 **seq 11000**。原有 W7 測試在第一次內容讀取時才暫停，晚於此窗口，因此仍會通過。

**確切修法：**第一次取得的長度須固定為本次查詢上限。較新的索引無法用於該快照時，退回以原長度為界的掃描，不得重新取樣擴大上限；加入「首次戳記取得後、索引快照取得前完成 append」的交握測試。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正