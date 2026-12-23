> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-41f57e5-1 | Medium | 依裁決不處理 | —（本輪不累計） | BC-35 登記尚未補齊；依本項清單第 0 點，三支釘值測試、coverage_map 與 L1 登記交由編排者整合處理，不計入結論。這不是「已修」。 |

## B 新發現

審查 HEAD：`62fcd3e0fd8b163b29b790d3b2442772bc109454`。已逐一審閱 `3f8f6fbf`、`1e635eca`、`c4cdd241`、`62fcd3e0`，沒有 merge commit。審查前後工作樹乾淨；未修改原始碼、測試或文件。

**清單核對結果：**

| 項目 | 結果 |
|---|---|
| 0．登記排除 | 依裁決處理，待補清單列於下一節。 |
| P1 list × 完整行／半行／多筆 × 送出／拒絕 | 六格通過。送出恰好一次；拒絕的 WARNING／WAL 各一筆。 |
| P1 reap × 完整行／半行／多筆 × 送出／拒絕 | 六格通過。line 路由半行不送出，記一筆 `client_gone_fragment`；其餘依路由送出或記錄拒絕。 |
| P2 無 backlog | 立即移除；測試確認 `console_list` 整體回應相等。 |
| P3 重複清理 | 通過；再次 list／reap／斷線不重複送出、記錄或 `ConsoleClose`。 |
| P4 結算期間停止 | 裝置移除、release、shutdown 通過；`console_detach` 的隱藏回應與後續結算亦通過。 |
| 自行構造反例 | 三項實跑通過：在途 TX 回 `NotSubmitted`；雙 console 的跨 chunk 完整行與殘片；命令啟動後再次 prune／reap。 |
| 2．回應與延遲 | 回應內容相關測試通過；靜態確認 RPC 不等待 UART 結算。新增 pending 集合掃描，未做新舊耗時量測，不能宣稱延遲數值完全相同。 |
| 3．指定驗收 | 第 2、3 項全部實跑完成，exit 0。 |

半行記錄的共用收尾也涵蓋正常斷線與 detach；未發現重複記錄的具體情境。新增測試沒有刪除既有案例或削弱斷言；本輪未修改凍結鎖或比較器。

**實際驗收命令**

共同環境：

```bash
CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-419-interactive-lease-target
CARGO_INCREMENTAL=0
CARGO_BUILD_JOBS=6
PYTHONDONTWRITEBYTECODE=1
```

以下命令均經 `heavy-slot serialwrap-v053 nice -n 10`，序列執行：

```bash
cargo test -p sw-core --features test-fakes \
  --test i355_orphan_input --test session_core_console \
  --test human_tx_lane --test session_core --test drain_release \
  --test i264_half_line --test tcp_console_lease -- --test-threads=1

cargo test -p sw-daemon --all-features \
  --test rpc_console --test dispatch -- --test-threads=1

cargo check --locked --target x86_64-pc-windows-gnu \
  -p sw-core -p sw-daemon --all-features

python3 -m tools.contracts check
python3 -m policy_check --repo .
```

各測試 binary 最後結果行：

```text
drain_release:
test result: ok. 221 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.76s
human_tx_lane:
test result: ok. 32 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.03s
i264_half_line:
test result: ok. 42 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 8.45s
i355_orphan_input:
test result: ok. 50 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.96s
session_core:
test result: ok. 90 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.15s
session_core_console:
test result: ok. 37 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.35s
tcp_console_lease:
test result: ok. 27 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.43s
dispatch:
test result: ok. 242 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 292.71s
rpc_console:
test result: ok. 55 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 14.54s
```

Windows 交叉編譯最後一行：

```text
Finished `dev` profile [unoptimized + debuginfo] target(s) in 5.25s
```

contracts 最後一行為 JSON，結果欄位為 `"findings":[],"ok":true`。policy 為 **25 pass、0 fail、2 warn（R-19／R-22）**，最後非空行：

```text
133 code(s) across 2 namespace(s) documented.
```

policy 此次沒有 PR context，不能替代 PR gate。

獨立反例由 stdin 提供原始碼，以 `rustc --test` 編譯至指定 target，再於 heavy-slot 執行：

```bash
~/.cache/serialwrap-cargo/solrev-v053-419-interactive-lease-target/review416-extra \
  review416_ --test-threads=1 --nocapture
```

```text
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 50 filtered out; finished in 0.06s
```

本輪沒有新增或修改 Python 測試檔。未跑完整 pytest、Docker、bundle 或 Windows 原生測試；未重跑紅燈 commit，因此不將實作者提供的紅燈結果計為本次實跑證據。

**NO FINDINGS**

## 既有碼待辦（不計入結論）

依本項第 0 點交由編排者整合：

- **BC-35**：補齊釘值集合、核准日期、`bc:BC-35` coverage／Rust-only 對應、23 個測試節點與 add-only L1 登記；再處理指定的三支 Python 契約測試。
- **BC-28 擴充**：登記以下 18 個節點。共同前綴為 `cargo:sw-core::i355_orphan_input::`：
  - `i416_p1_list_{full_sent,full_rejected,half_sent,half_rejected,multi_sent,multi_rejected}`
  - `i416_p1_reap_{full_sent,full_rejected,half_fragment_recorded,half_rejected,multi_sent,multi_rejected}`
  - `i416_p2_no_backlog_removed_immediately`
  - `i416_p3_cleaned_again_no_duplicate`
  - `i416_p4_stop_during_settlement`
  - `i416_two_consoles_cleaned_together`
  - `i416_command_starts_during_settlement`
  - `i416_hidden_while_settling`

無新增無關既有碼待辦。

## 對裁決的異議（不計入結論）

無。

結論：可放行