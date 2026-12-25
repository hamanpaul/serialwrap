> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

無（第 1 輪，沒有前輪報告）。

## B 新發現

### 審查清單逐點結果

**1. M1、M2（滿載、優先序、關機與停止；歸還容量）— 沒有發現差異。**
- **M1**：`BoxSender`／`BoxReceiver` 底層仍是 `crossbeam bounded(cap)`，容量、FIFO、`Full`／`Timeout`／`Disconnected` 都由 crossbeam 決定，只多一層 Box。
- **mailbox 分支順序**：`lane_kind()` 與修正前 match 的順序逐一相同。safety lane 不判依賴；control lane 依序為 barrier、同 epoch 的 `WorkerStopped`、依賴 RX、立即回傳。
- **M2 閘門**：`count` 與 `waiters` 都用 SeqCst，接收端先減再讀 `waiters`，推演後沒有遺失喚醒。最後一個 `GatedReceiver` drop 會喚醒卡住的送出端並回 `Disconnected`。
- **名額歸還**：mailbox 兩處經 `raw()` 收到 data 後都有 `mark_received()`，其餘走 `try_recv()`，沒有漏還名額的路徑。
- **「值已取走、名額未還」的瞬間**：reader 停止時的 `try_send` 可能回 `Full`。這等同修正前「`try_send` 先於 actor 取件」的合法順序，`mark_received` 在任何處理之前，不構成可觀察差異。
- **反覆配置**：
  - data lane 每 31 筆配置並釋放一塊，約 2.2 KB。
  - control 每筆一次 Box。
  - `deferred_control` 只在清空且容量超過 16 時歸還。
  - 以上都不是熱點；但 RX CPU 守門數字無效，見第 4 點。
- **`Mailbox::new` 的 data 容量**：`gated()` 對 0 會 panic；產品碼只傳 `MAILBOX_DATA_CHUNKS_CAP`（1024），不受影響。

**2. M3（缺鍵、null、數字格式、非 ASCII、超長；是否共用紀錄）— 通過。**
- golden 確實出自未修改的 arbiter：`git diff dded13da 41795fa2 -- arbiter.rs` 為空，golden 之後沒再動過，內容與實作者留存的 `m3_golden_base.txt` 相同。
- 我在 41795fa2 的獨立副本實跑：golden 測試綠、每筆記憶體測試紅（4,068 B）。HEAD 兩支皆綠。
- 逐項比對 `complete`／`cancel`／`flush`／`finish_unstarted`／`revert`／`expire_human_gate`／`finish_pending_human`：`done_at` 的「truthy」與「非 null」兩種判定都保留，`detail` 仍接在最後。
- 讀取端只有 `get()`／`error_codes()`／`records_for_test()`。state.json、WAL META、事件輸出不直接持有紀錄。

**3. M4（建立失敗、關機與最後事件、收回與新事件）— 通過。**
- 新建與結束都在同一把 state 鎖內判定，我推導確認 `inflight <= workers <= max` 恆成立，排入佇列的 job 一定有空閒 worker 取走。逾時醒來的 worker 會先取佇列再決定結束。
- stop 之後已受理的 job 仍會跑完；abort 與 unreaped 路徑沒變。
- 建立失敗的輸出與 Python `dispatch()` 的 except 分支逐鍵相同：釋放名額、`fire_failed`、`reason` 為 `can't start new thread`。
- CPython 把 work item 留在佇列是基線的潛在缺陷，Rust 不重現。我認為可接受，請編排者依 M5 確認。
- 修正 commit 在測試加了 `wait_inflight`，沒有削弱斷言：`fire_completed` 寫在釋放名額之前，Python 也是如此。

**4. 量測 — 數字與原始資料相符，沒有把沒量到的說成省下；但守門與驗收第 3 項尚未成立。**
- heap、量測台中位數與比值、體積 +2,456 B，我都重算核對過。
- 候選執行檔由 1c8ba7ff 建置；基準樹的關鍵檔案雜湊等於 dded13da。
- 60 KB 目標未達（83,654 B），已如實寫明。
- 量測台對所有列的判定都是 INVALID 或證據不足（load 4.9～35.6）。細節見 V053-0602d2b-1。

**其他核對**
- `p8_upstream_interfaces.rs` 的型別釘選改為 `ControlSender`：nodeid 不變，仍釘單一型別，lock 檔沒動；屬 M1 必要的內部介面變更。
- 既有測試檔的修改全是型別替換，沒有斷言變動。
- `contracts/`、`resources.rs`、`Cargo.toml`／`Cargo.lock` 沒有變動。

### 實際執行的命令與最後一行

本次 diff 沒有新增或修改 Python 測試檔，未跑 pytest。cargo 命令都經 `light-slot`。

| 命令 | 最後一行 |
|---|---|
| `cargo test -p sw-core --features test-fakes --test v053_mem_queues --test v053_mem_command_record --test v053_mem_dispatcher` | `test result: ok. 10 passed; 0 failed`（另兩個為 2 passed、11 passed） |
| 同上，`--test event_dispatcher --test event_engine --test arbiter` | `test result: ok. 8 passed; 0 failed`（另兩個為 21、38 passed） |
| 同上，`--test mailbox --test rx_reader --test p8_upstream_interfaces` | `test result: ok. 35 passed; 0 failed`（另兩個為 22、1 passed） |
| 同上，`--lib lane` | `test result: ok. 4 passed; 0 failed; … 138 filtered out` |
| `cargo check -p sw-core -p sw-daemon -p sw-cli` | `Finished dev profile`（警告全在未改動的 uart_bridge 區段） |
| `cargo check -p sw-core -p sw-daemon --target x86_64-pc-windows-gnu` | `Finished dev profile` |
| `python3 scripts/rust/check_cfg_boundary.py` | rc=0 |
| `python3 -m tools.contracts check` | `"findings":[],"ok":true`，rc=0 |

紅燈確認（`git archive` 到快取目錄的獨立副本，跑完已刪除）：

| commit | 測試 | 結果 |
|---|---|---|
| 21bb50ac | `v053_mem_queues` | 4 passed、2 failed |
| 62555b7f | `v053_mem_queues` | 7 passed、3 failed |
| d8b8c48b | `v053_mem_dispatcher` | 5 passed、6 failed |
| 41795fa2 | `v053_mem_command_record` | golden ok、記憶體 FAILED |

未實跑：sw-core／sw-daemon／sw-cli 整包、`policy_check`、量測台。

### Finding

High／Medium：**NO FINDINGS**

- **V053-0602d2b-1 [Low]** `changelog.d/v053-d1-memory.md:17` — 量測沒有達到 brief 的條件。
  - 量測台對每一列的判定都是 INVALID 或證據不足；fragment 改用「load ≤10 可用」列出數字，這條放寬條件在我拿到的裁決節錄裡找不到出處。
  - 全速 RX CPU 可用的 4 輪都是本版較高（1.006～1.061，其中一輪超過 1.05），守門不能視為通過。
  - 4／8 READY、1,000 筆命令後、RX 100 MB 後、RPC ping、console 回顯、啟動時間、同量法的 0.5.2 對照都沒量。
  - 原始資料只在 `/tmp/sw.Q04mdG/`，重開機就消失。
  - fragment 裡「正式數字待安靜時段重量」會原樣併進 CHANGELOG。
  - 修法：先把 `/tmp/sw.Q04mdG/{bench,heap,rig}` 複製到 b-log。安靜時段依 brief 重量至少 5 輪並補齊缺項，再用有效數字改寫 fragment、刪掉待辦語句。若「load ≤10」確為編排者裁決，請補進 `rulings/v053.md`。
- **V053-0602d2b-2 [Low]** `crates/sw-core/tests/v053_mem_dispatcher.rs:297-333` — `m4_first_event_latency_close_to_warm_dispatch` 以實時判定（冷啟動中位數 ≤ 暖機中位數＋5 ms）。
  - 這屬於「測試的決定性」第 1 點與 T8 要逐支裁決的類型。
  - 本機 load 7 下通過，我沒有重現失敗。
  - 修法：由編排者就實作者提的 SPEC-GAP 定案。或改成只印數字、不判定；「第一個事件不等任何計時器」已由 `m4_first_event_spawns_exactly_one_worker` 以可計數的事實涵蓋。
- **V053-0602d2b-3 [Low]** `crates/sw-core/tests/v053_mem_command_record.rs:553-556` — 設了 `SW_V053_M3_WRITE_GOLDEN` 時，golden 測試寫檔後直接回傳通過、不做比對。
  - 修法：把重產移到 `#[ignore]` 的獨立測試，或寫檔後仍照常比對。
- **V053-0602d2b-4 [Low]** `crates/sw-core/src/lane.rs:108,133,155,165,465` — 產品碼沒有呼叫端的公開方法：`BoxSender::send_deadline`、`BoxSender::same_channel`、`BoxReceiver::recv_deadline`、`BoxReceiver::iter`、`GatedReceiver::iter`。
  - 覆蓋率 K6 要求逐一確認後刪除，否則 sw-core 的未覆蓋行數會增加。
  - 修法：刪掉沒有呼叫端的包裝，或補上單元測試。

## 既有碼待辦（不計入結論）

- `crates/sw-core/src/uart_bridge.rs` 在非 test-fakes 建置有 4 個既有警告（`:4543` 多餘的 `mut`、`:580` `reserve_rescue` 未使用、`:684` `kind` 未讀、`:1982` 起三個未使用方法），與本輪修正無關。
- `docs/rust-refactor/plans/08-slice23-login-events.md:2049` 仍寫事件處理執行緒為固定 8 條，可在整合時順手更新。

## 對裁決的異議（不計入結論）

無。

結論：可放行