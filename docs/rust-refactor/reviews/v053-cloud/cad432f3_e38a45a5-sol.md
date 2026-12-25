> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-bbf36f6-1 | Medium | 已修 fb09041f（紅燈測試 55d82771） | 0 | 前輪已核對。`cad432f3..e38a45a5` 沒有碰 `crates/sw-cli`，結論不變。 |
| V053-bbf36f6-2 | Medium | 已修 1f13f4e1（Windows 證據：run 51812835230，head cad432f3） | 0 | 我自行以 `gh api` 取回 `rust-windows-hosted`（job 160181621921，結論 success）的 log，五支 F2 測試都是 `ok`，整份 log 沒有 `FAILED`。行號與證據鏈見 B 第 2 點。 |
| V053-bbf36f6-3 | Low | 已修 a11c97a1（配合 3cb4ebbb） | 0 | 前輪已核對，本輪未動。 |
| V053-bbf36f6-4 | Low | 已修 192bce96（紅燈測試 483b0620） | 0 | 前輪已核對。cad432f3 的 Linux CI 兩支 `f4_stderr_*` 都是 `ok`。 |
| V053-bbf36f6-5 | Low | 已修 1dc26670 | 0 | 前輪已核對，本輪未動。 |
| V053-cad432f-1 | Low | 未修（實作者回報收進 low-backlog） | 1 | `f2_windows_tighten_failure_refuses_open_without_writing` 第 (1) 段的 handle 仍同時缺 `READ_CONTROL` 與 `WRITE_DAC`。Low，不擋放行。 |

## B 新發現

### 審查清單逐點結果

**1. 讀取失敗階段的所有地方：除了提示文字，與 dded13da 相同（本輪沒有變動）。**

- `git diff --stat cad432f3 e38a45a5` 只有 `crates/sw-daemon/src/daemon_main.rs`（+5/−1）。
- `git diff --stat dded13da e38a45a5 -- crates/sw-cli/src` 仍是前輪那四個檔：`cli_trace.rs`、`client.rs`、`event_cmd.rs`、`rpc_cmds.rs`。
- 重新 grep `fail_stage`／`FailStage`：
  - 寫入端只在 `client.rs` 的各回傳點。
  - 讀取端只有 `rpc_cmds.rs:369` 與 `event_cmd.rs:247`，兩處都只把值傳給 `-v` 的提示函式。
- 讀 `RpcFailure` 的地方（重試迴圈、`daemon_cmd.rs`、`rollback.rs`、`graceful_stop.rs`、`setup_cmd.rs`）本輪沒有被碰到，前輪逐項核對的結論沿用。

**2. Windows 測試：已在 Windows 上實際執行並通過，證據可追溯到 commit。**

- `gh run view 51812835230`：`workflow_dispatch`，`headSha` 是 cad432f3，`rust-windows-hosted` 結論 success。
- job log（我存於 `/tmp/sw.wZzpth/win.log`）：
  - L2578 `f2_tighten_failure_refuses_sink_without_writing_and_notices_once ... ok`
  - L2579 `f2_file_sink_creates_and_tightens_existing_log ... ok`
  - L3544 `f2_windows_existing_file_with_other_read_is_tightened_and_preserved ... ok`
  - L3545 `f2_windows_new_file_blocks_inherited_group_read_dacl ... ok`
  - L3546 `f2_windows_tighten_failure_refuses_open_without_writing ... ok`
- 這三支 `f2_windows_*` 在 `sw_pal` 的 `unittests src\lib.rs` 內（50 支），是原生 Windows 執行檔，不是替身。
- 這三支沒有 `#[ignore]`，三支範圍內也沒有提前 `return`。前輪卡在開檔那一行的兩支現在通過，表示 `assert_owner_only_dacl` 已在 Windows 上被求值。
- 同一份 log 有 262 個 `test result: ok`，沒有非 0 的 failed。release 產物的匯入檢查 `"forbidden":[]`。
- F2 的程式自 cad432f3 之後沒有改動，證據對 e38a45a5 仍然有效。
- 規則 2 的要求（手動觸發、三支真的執行並通過、不以本機替身代替）已滿足。

**3. 上一輪每一項的處理：見 A。** 兩條 Medium 都已修並有證據；四條 Low 修了三條，剩一條收進 low-backlog。

### 本輪 commit e38a45a5 的審查

- **改動內容**：`run_with_hooks`（只在 `test-fakes` 編譯）回傳前多呼叫一次 `daemon_log::flush(LOG_FLUSH)`，與產品入口 `run()`（`daemon_main.rs:1288-1291`）的收尾一致。
- **CI 紅燈屬實**：我取回 job 160181621653 的 log，唯一的失敗是 `daemon_process::shutdown_wal_sync_failure_exits_1`，在 `daemon_process.rs:1683`（53 passed／1 failed）。workflow 帶 `--no-fail-fast`，其餘執行檔都跑完了。
- **成因與程式相符**：`test-fakes` 建置下 `stderr_sink()` 走預設的非同步 `StderrSink`。child 測試在 `run_with_hooks` 回傳後立刻 `std::process::exit`，寫入執行緒可能還沒寫出最後一行。
- **不是用測試掩蓋產品缺陷**：
  - `sw-daemon/src` 的結束點只有 `main.rs:17`（launcher）、`main.rs:21`（同步 `eprintln!`）、`main.rs:28`（經 `run()`，已沖刷）、`daemon_main.rs:1062`（先 `flush` 再 exit）。
  - `sw-pal/src` 唯一的結束點是 `process/windows.rs:389`，只轉交子行程的結束碼。
- **對其他測試的影響**：
  - `flush` 在寫入執行緒未啟動時直接回 `true`，執行緒已結束時直接回 `false`。
  - 佇列為空時立即返回，上限 2 秒，等待目標在進入時固定。
  - 所以 in-process 測試不會卡住，也沒有測試的斷言被改動。
  - 它不安裝也不移除全域 sink，`install_log: false` 的語意不變。
- **紅燈重現**：我沒有重現修正前的失敗（不能改工作樹）；CI log 的失敗簽章與成因一致。
- **尚缺的證據**：`origin/fix/v053-fr-io` 已在 e38a45a5，但 `gh run list` 沒有這個 commit 的 run。`rust-linux-cargo` 轉綠目前只有本機證據，請編排者重新觸發後確認。這不列為 finding：改動只在測試掛鉤，下表已涵蓋所有使用 `run_with_hooks` 的測試檔。

### 實跑命令與最後一行

全部經 `light-slot`，`CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-fr-io-target`，PATH 去掉 `/mnt/*`。

| 命令 | 結果 |
|---|---|
| `cargo test -q -p sw-daemon --features test-fakes --test daemon_process -- --exact shutdown_wal_sync_failure_exits_1`，連跑 25 次 | 25 次通過、0 次失敗；最後一行 `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 54 filtered out; finished in 0.16s` |
| `cargo test -p sw-daemon --features test-fakes --no-fail-fast --test daemon_process --test shutdown_order --test event_lifecycle` | 54 passed（1 ignored）／4 passed／`test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 15.28s` |
| 同上，`--test restart_after_commit --test mcu_rpc --test i420_yaml_target_authority_rpc` | 4 passed／11 passed／`test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 46.18s` |
| 同上，`--test issue311_window_regression --test handoff_stop` | `issue311_window_regression`：`test result: ok. 44 passed; 0 failed; …`。`handoff_stop`：22 passed／2 failed，就是那兩支缺特製 CLI 的既有失敗（訊息為「缺少 SW_TEST_SERIALWRAP_NO_FAKES」與「找不到 feature CLI 對應的 release-manifest.json」）；cad432f3 的 Linux CI 上兩支都是 `ok`。 |
| `cargo check -p sw-daemon --features test-fakes --tests --bins --target x86_64-pc-windows-gnu` | rc=0，`Finished` |
| `python3 -m tools.contracts check` | `ok=True`、`findings=[]` |

- 本次 diff 沒有新增或修改 Python 測試檔。
- 沒有執行：整個 crate 的全部測試、release 建置、任何 Windows 程式。
- 審查結束時工作樹乾淨。

### Findings

NO FINDINGS

## 既有碼待辦（不計入結論）

- V053-cad432f-1（Low）仍在：測試 handle 補上 `READ_CONTROL`，讓唯一缺的權限是 `WRITE_DAC`，下次動 F2 時一併處理並在 Windows 上重跑。
- e38a45a5 還沒有 CI 結果，請重新觸發 `rust.yml` 並確認 `rust-linux-cargo` 轉綠。
- `rust-windows-com` 有兩個 job（160164786990、160181621920）卡在沒有 runner 的 `windows-com-bench` 群組；run 51812835230 因此整體仍是 pending。由編排者決定是否取消。
- 前輪列的兩項沿用：`WalIndex::hint()` 要求第一個可見列在位移 0；收緊 DACL／權限不能撤銷別的行程先前取得的讀取 handle。
- 待編排者登記：
  - stderr 丟棄提示行的位置與計數語意寫進 `contracts/daemon_logging.yaml`。
  - F8 在 `-v` 下提示文字相對 dded13da 的改變。
  - 前輪列出的 5 個測試節點登記 L1 鎖。

## 對裁決的異議（不計入結論）

無。

結論：可放行