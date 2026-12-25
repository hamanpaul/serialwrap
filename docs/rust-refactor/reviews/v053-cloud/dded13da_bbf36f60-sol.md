> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

無（本分支沒有前輪報告）。

## B 新發現

### 審查清單逐點結果

1. **每列情況是否有修正拿掉就轉紅的測試**：有，兩處保留。
   - F1(a)～(d)、F2(a)(b)(c) 的 POSIX 部分、F4(a)～(d)、F5(a)～(d)、F6、F7(a)(b)、F8 六格都有對應測試，本輪實跑通過。
   - F3 的兩支測試斷言的是 `Effect::Warn` 與 rig 的 warn 通道，不是真的讀 `serialwrapd.log`，與 brief「核對整個 log 檔」字面不同（列 Low）。
   - F2 的 Windows 三支測試只在 Windows 編譯，至今沒有執行過（見 V053-bbf36f6-2）。
2. **F1、F2 權限與開檔之間的空檔**：靜態審查沒有找到。
   - POSIX 以單一 `open(O_CREAT|O_APPEND|O_NOFOLLOW, 0600)` 建檔，再於同一個 fd 上 `fchmod` 與 `fremovexattr`。
   - Windows 建檔時以 `SECURITY_ATTRIBUTES` 帶受保護 DACL，既有檔於同一個 handle 上 `SetSecurityInfo`；型別檢查、符號連結檢查都在收緊之前。
   - **Windows DACL 沒有在 CI 原生測過**：`gh run list --branch fix/v053-fr-io` 與 `--commit bbf36f60` 都是空的（`rust.yml` 只在 PR 或手動觸發時執行）。
3. **F4**：沒有找到缺陷。
   - 丟棄計數：佇列滿或寫入端不在時累加，寫入端恢復後先補一行計數。
   - 關機沖刷：`run()` 結束前 `daemon_log::flush`，檔案與 stderr 合計上限 2 秒。
   - 致命訊息順序：`fatal()` 先等檔案、再有界等 stderr 佇列、最後同步寫出；`f4_startup_failure_messages_remain_complete_and_ordered` 通過。
   - 執行緒：多一條 `daemon-stderr`，第一筆寫出時才建立，閒置停在條件變數。stderr 永久塞住時它會卡在 `write`，但不擋行程結束（F4(b) 實跑 rc=0）。
4. **F5、F6**：沒有找到缺陷。
   - 串流分類器逐狀態對照 `pyjson::loads`、`decode_utf8_replace`、`py_strip`，沒有發現語意差異。
   - 既有的 `i272_equivalence_*` 以 1～65536 的塊大小對 0.5.2 參考實作比對，小塊會強制走新的串流與跨塊路徑；連同輪替中查詢的 `i272_w7_rotation_midway_*`，本輪全部通過。
5. **對外輸出與數字**：
   - 有一處未登記的改變（V053-bbf36f6-1）。
   - F4 的 stderr 丟棄提示行與 F8 的新提示文字，實作者已列在 SPEC-GAPS，待編排者登記契約。
   - 體積與 F5／F6 耗時沒有重建 release 複核。靜態確認 `uart_bridge.rs` 零改動，`wal.rs` 只動 `range_snapshot` 與 `available_from_seq`，append 路徑沒動；首列雜湊每代檔案只算一次。
   - 實作者回報寫「不碰 `graceful_stop.rs`」，檔案確實沒改，但它的輸入變了（見 V053-bbf36f6-1）。

### 實跑命令與最後一行

全部經 `light-slot`，`CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-fr-io-target`。

| 命令 | 結果 |
|---|---|
| `cargo test -p sw-core --features test-fakes --lib wal::` | `test result: ok. 33 passed; 0 failed; 0 ignored; 0 measured; 109 filtered out; finished in 20.57s` |
| `cargo test -p sw-core --features test-fakes --test daemon_log --test f2_log_permissions --test wal_f5_mem` | 40 passed／2 passed／`test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.33s` |
| `cargo test -p sw-pal --features test-fakes --lib fs_ops` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 72 filtered out; finished in 0.00s` |
| `cargo check -p sw-pal --features test-fakes --tests --target x86_64-pc-windows-gnu` | rc=0（Windows 測試模組只做到型別檢查） |
| `cargo test -p sw-cli --features test-fakes --test daemon_log_cli` | `test result: ok. 19 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s` |
| `cargo test -p sw-daemon --features test-fakes --test daemon_log --test dispatch --test i419_rpc -- f1_ f3_ f4_ f7_ l3_` | 10 passed／2 passed／`test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 23 filtered out; finished in 0.03s` |

本次 diff 沒有新增或修改 Python 測試檔。沒有執行：整個 crate 的測試、release 建置與體積量測、任何 Windows 程式。

### Findings

**V053-bbf36f6-1 [Medium]** `crates/sw-cli/src/client.rs:335-340、355-366` — F8 讓「AF_UNIX 不可用」與 `resolve_tcp` 失敗從回 `None` 改成回 `Some(RpcFailure{phase: Connect, maybe_sent: false})`。這個值不只給提示用，其他既有判斷也讀它，於是兩處與提示無關的行為跟著變了；brief 規定對外輸出只有 F8 的 stderr 文字會改，這兩處沒有登記、沒有測試、回報也沒提。

- 情境一（JSON 欄位值改變）：
  - 輸入：`SERIALWRAP_ENDPOINT=tcp://no-such-host.invalid:48700 serialwrap setup --rollback`，或 Windows 上指到 unix endpoint。
  - 路徑：`rollback.rs:195-212` 的 `ping_health`。
  - 預期（dded13da）：`failure` 為 `None`，走 `refusal_reason("SOCKET_ERROR")`，detail 為 `"reason":"probe_failed"`。
  - 實際：走 `Some(failure)` 分支，detail 變成 `"reason":"rpc_error"`。
- 情境二（Windows 排程工作被硬停）：
  - 輸入：`windows-task` 模式，endpoint 主機名解析失敗或為 unix endpoint，執行 `serialwrap daemon stop`／`service stop`。
  - 路徑：`graceful_stop.rs:908` 的 `call_stop` 由 `Reached` 變 `Unreachable`；`wait_daemon_gone` 因 ping 不通且無行程身分立即回 true；`graceful_stop.rs:244` 於是查排程工作，Running 就 `/End`。
  - 預期（dded13da）：不執行 `/End`，回報 graceful。
  - 實際：多執行一次 `schtasks /End`，`graceful:false`，`ran` 多一筆。
- 修法（擇一）：
  1. 還原 `client.rs` 這兩處為 `None`，改在 `emit_rpc_failure_hint` 的 `None` 分支把 `SOCKET_ERROR` 也視為連線階段（送出後的 socket 錯誤一律帶 `Some`，不會誤判）。
  2. 保留現況，但逐一列出受影響的讀取端（rollback `reason`、`call_stop` 的 `/End` 規則、`request_handoff` 不再寫 `LAST_REFUSAL`），各補一支測試鎖定新行為，並在回報列為待編排者登記的行為變更。

**V053-bbf36f6-2 [Medium]** `crates/sw-pal/src/fs_ops/windows.rs:341-585` 與同檔三支 `f2_windows_*` 測試 — brief F2 要求 Windows 行為以 Windows CI 原生測試驗證，但 bbf36f60 沒有任何 Windows 執行證據，CI 也沒有這個分支的執行紀錄。

- 影響：FR-io-02 原本就是 Windows 的 High，目前修正的 Windows 半邊只通過交叉編譯的型別檢查，`OwnerOnlyDacl`、`SetSecurityInfo` 這些 unsafe Win32 呼叫從未跑過。
- 需要原生結果才能排除的具體風險：開檔權限是 `FILE_APPEND_DATA | FILE_READ_ATTRIBUTES | WRITE_DAC | SYNCHRONIZE`，沒有 `READ_CONTROL`。`SetSecurityInfo` 若在這種 handle 上回 `ERROR_ACCESS_DENIED`，Windows 的記錄檔 sink 會每次開檔都被拒、完全不寫檔。這點我沒有把握，只能靠原生執行判定。
- 修法：對 bbf36f60 開 PR 或手動觸發 `rust.yml` 的 `rust-windows-hosted`，取得 `cargo test --workspace` 中 `fs_ops::windows::tests::f2_windows_*` 三支與 `f2_log_permissions` 兩支的 PASS 紀錄，run URL 與 commit 寫進回報。若 `SetSecurityInfo` 被拒，開檔權限補 `READ_CONTROL` 後重跑。

**V053-bbf36f6-3 [Low]** `crates/sw-core/tests/session_core_lease.rs:1723`、`crates/sw-daemon/tests/i419_rpc.rs:963` — F3 測試只核對 warn 通道，沒有讀真正的 `serialwrapd.log`。修正拿掉時仍會轉紅，但 panic hook 與結算兩條路徑合起來的檔案內容沒有端到端鎖住。修法：加一支以 `FileSink` 實際落檔後搜尋標記字串的測試。

**V053-bbf36f6-4 [Low]** `crates/sw-core/src/daemon_log.rs:447-466`（`next_item`）— 丟棄提示優先於佇列中較早入列的行寫出，恢復後 stderr 上「已捨棄 N 行」會排在被丟之前就入列的行前面。修法：記下發生丟棄時的佇列位置，或在文件註明提示行不保證位置。

**V053-bbf36f6-5 [Low]** `crates/sw-core/src/session_core.rs:10695` — `attach_after_op_panic` 的註解仍寫「`panicked` 為 panic 訊息」，實際已改為 op 類別。修法：更新註解。

## 既有碼待辦（不計入結論）

- `WalIndex::hint()`（`crates/sw-core/src/wal/read.rs` 的 `first: self.first?`）要求第一個可見列位於位移 0。現行檔第一行若是空行或損壞列（外部改動或殘留半列造成），這一代檔案的範圍查詢永遠由檔頭掃描，與 FR-io-06 同類，但不是本輪引入。
- `SetSecurityInfo`／`fchmod` 收緊不能撤銷其他行程在收緊前已取得的讀取 handle。這是「不取代既有檔」（F1）的必然結果，建議在文件註明。

## 對裁決的異議（不計入結論）

無。

結論：需修正