> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-bbf36f6-1 | Medium | 已修 fb09041f（紅燈測試 55d82771） | 0 | `client.rs` 的「AF_UNIX 不可用」與 `resolve_tcp` 失敗兩處，`RpcFailure` 與 errno 都還原成 dded13da 的值。提示改讀新增的 `RpcOutcome.fail_stage`。兩支新測試（rollback 的 `reason` 維持 `probe_failed`、windows-task 不查排程工作也不 `/End`）在 HEAD 實跑通過。 |
| V053-bbf36f6-2 | Medium | 未修（已實跑並提交修正，但沒有通過紀錄） | 1 | bbf36f60 確實在 Windows 上跑過，結果 3 支失敗；修正 1f13f4e1 之後沒有任何 Windows 執行。詳見 B 第 2 點。 |
| V053-bbf36f6-3 | Low | 已修 a11c97a1（配合 3cb4ebbb） | 0 | 新測試以真的 `FileSink` 落檔，安裝與產品入口相同的 `install_panic_hook`，讀整個記錄檔搜尋標記字串。實跑通過。3cb4ebbb 只是把 hook 原樣搬進 `daemon_main`。 |
| V053-bbf36f6-4 | Low | 已修 192bce96（紅燈測試 483b0620） | 0 | 以 `drop_mark`／`popped` 讓提示行排在丟棄前已入佇的行之後。逐一推演了多次丟棄、寫提示時再丟棄、關閉中、寫入端已結束、`flush` 等待條件，沒有發現卡住或漏報。 |
| V053-bbf36f6-5 | Low | 已修 1dc26670 | 0 | 只改註解，內容與現行程式相符。 |

## B 新發現

### 審查清單逐點結果

**1. 讀取失敗階段的所有地方：除了提示文字，與 dded13da 相同。**

- `git diff dded13da cad432f3 -- crates/sw-cli/src` 只有 4 個檔有差異：`cli_trace.rs`、`client.rs`、`event_cmd.rs`、`rpc_cmds.rs`。
- `client.rs` 的差異只有新增 `FailStage`、`fail_stage` 欄位和回傳 tuple 的第四個值；每個回傳點的回應、errno、`RpcFailure` 都與 dded13da 相同。
- `rpc_cmds.rs` 與 `event_cmd.rs` 的差異只有提示函式的呼叫與本體；自動啟動後的重試呼叫已還原成 dded13da 的 `client::call`／`rpc_call_origin`。
- 讀 `RpcFailure` 的地方都沒有改動，輸入值也沒變：
  - `client.rs` 的重試迴圈
  - `daemon_cmd.rs:762-775`（`maybe_autostart_on_demand`，由 `rpc_cmds.rs:276` 起與 `event_cmd.rs:118` 起呼叫）
  - `rollback.rs:191-212`、`rollback.rs:233`
  - `graceful_stop.rs:496-507`、`807-827`、`900-908`
  - `setup_cmd.rs:2309`
- 讀 `fail_stage` 的地方只有 `emit_rpc_failure_hint`（`rpc_cmds.rs:364-370`、`event_cmd.rs:242-248`），只在 `-v` 且回應不是 ok 時寫一行 stderr；結束碼與 stdout JSON 不受影響。
- 提示文字相對 dded13da 的改變（connect 逾時與 `INVALID_ENDPOINT` 印連線提示；send／recv／空回應／無效回應印「請求可能已送達」）都在 F8 範圍內，實作者已列在 SPEC-GAPS，待編排者登記。

**2. Windows 測試：跑過修正前的版本並失敗；修正後還沒跑，回報已寫明待取得。**

- `gh run view 51807551092`：head 是 bbf36f60，`rust-windows-hosted`（job 160164787306）結論為 failure。
- log（`/tmp/sw.eIwJHR/win-hosted.log`）與回報一致：
  - `f2_windows_new_file_blocks_inherited_group_read_dacl`、`f2_windows_existing_file_with_other_read_is_tightened_and_preserved` 都在 `open_append_private(...).unwrap()` 得到 `[WinError 5] Access is denied`。
  - `f2_log_permissions::f2_file_sink_creates_and_tightens_existing_log` 失敗。
  - `f2_windows_tighten_failure_refuses_open_without_writing`、`f2_tighten_failure_refuses_sink_without_writing_and_notices_once` 通過。
- 錯誤格式是 `windows_win32_error` 加檔名，只有 `SetSecurityInfo` 那條路徑會產生，所以「缺 `READ_CONTROL`」的診斷與證據相符。
- `origin/fix/v053-fr-io` 已在 cad432f3，但 `gh run list --branch fix/v053-fr-io` 只有上面那一筆。1f13f4e1 沒有在 Windows 上執行過。
- 兩支失敗的 `f2_windows_*` 都停在開檔那一行，後面的 `assert_owner_only_dacl`（受保護旗標、只含三組 SID、沒有 Users／Everyone）至今沒有在 Windows 上被求值過。FR-io-02 的 Windows 部分目前沒有任何通過證據。
- 我嘗試自己取得原生結果但失敗：`sw-pal` 的 lib 測試以 `x86_64-pc-windows-gnu` 建置並連結成功，但經 WSL interop 執行 `./sw_pal-dc621de0a1752388.exe f2_windows --test-threads=1` 回 `WSL ERROR: UtilAcceptVsock:281: accept4 failed 110`；換了 `/run/WSL/` 下另外三個 interop socket 也一樣。
- 需要的動作：
  1. 在 cad432f3 重新觸發 `rust.yml`（`gh workflow run rust.yml --ref fix/v053-fr-io`）或開 PR。
  2. 在 `rust-windows-hosted` 的 log 確認上述五支都是 `ok`，把 run URL 與 commit 寫進回報。
  3. 仍回 WinError 5 時改用實作者列的備案 `SetKernelObjectSecurity`，再重跑。
- 再觸發一次不會被 bbf36f60 那次卡住：`rust-windows-hosted` 的 concurrency 以 run id 分組，仍在排隊的 `rust-windows-com` 只佔自己的 `windows-com-bench` 群組。

**3. 上一輪每一項的處理：見 A。** 兩條 Medium 一條已修、一條缺證據；三條 Low 都修了。

### 實跑命令與最後一行

全部經 `light-slot`，`CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-fr-io-target`，PATH 去掉 `/mnt/*`。

| 命令 | 結果 |
|---|---|
| `cargo test -p sw-cli --features test-fakes --test daemon_log_cli --test service_wintask --test update_guard` | 20 passed／9 passed／`test result: ok. 21 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.54s` |
| `cargo test -p sw-core --features test-fakes --test daemon_log` | `test result: ok. 41 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.29s` |
| `cargo test -p sw-daemon --features test-fakes --test f3_panic_log_file --test daemon_log` | 26 passed／`test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s` |
| `cargo test -p sw-pal --features test-fakes --lib --target x86_64-pc-windows-gnu --no-run` | `Finished`，連結成功（沒有執行） |
| `cargo check -p sw-daemon -p sw-cli --tests --bins --target x86_64-pc-windows-gnu` | rc=0 |
| `python3 -m tools.contracts check`（直接執行） | `"findings":[],"ok":true` |

- 本次 diff 沒有新增或修改 Python 測試檔。
- 沒有執行：整個 crate 的測試、release 建置、任何 Windows 程式。
- 紅燈證據沒有重現（不能改工作樹）。靜態確認：兩支 CLI 測試在 bbf36f60 的 `Some(RpcFailure{Connect})` 下必然走 `rpc_error` 與 `/End`；丟棄提示測試在舊的 `next_item` 下，提示行會排在保留的 DEBUG 行之前。

### Findings

**V053-cad432f-1 [Low]** `crates/sw-pal/src/fs_ops/windows.rs:1155` — `f2_windows_tighten_failure_refuses_open_without_writing` 第 (1) 段開的 handle 同時缺 `READ_CONTROL` 與 `WRITE_DAC`。1f13f4e1 之後，它已不能單獨證明「只缺 `WRITE_DAC` 就被拒」；實作者也自行回報了這點。修法：該 handle 的權限補上 `READ_CONTROL`，讓唯一缺的權限是 `WRITE_DAC`，連同 A 的 V053-bbf36f6-2 一起在 Windows 上驗證。

沒有 High／Medium 的新發現。

## 既有碼待辦（不計入結論）

- 前輪列的兩項仍在：`WalIndex::hint()` 要求第一個可見列在位移 0；收緊 DACL／權限不能撤銷別的行程先前取得的讀取 handle。
- 實作者回報 sw-daemon `handoff_stop` 有兩支既有失敗（缺特製 CLI）；本輪 diff 沒有碰相關程式，我沒有實跑。
- stderr 丟棄提示行還沒寫進 `contracts/daemon_logging.yaml`，位置與計數語意待編排者登記。
- 本輪新增的 5 個測試節點待整合時登記 L1 鎖。

## 對裁決的異議（不計入結論）

無。

結論：需修正