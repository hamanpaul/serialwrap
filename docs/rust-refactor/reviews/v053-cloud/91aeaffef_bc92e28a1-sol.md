> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

1. **停止狀態與行程歸屬**　逐一核對 `9baa843f0`、`75e9c52b2`、`bc92e28a1`，未發現本輪新增「已停止卻報卡住」「把別的行程報成卡住」或「仍在執行卻報已停止」的反例。即使兩次 `status` 都讀到 D，只要末次 `stat` 的同世代行程已轉為 Z／X／x，就回 `stopped` 並清除診斷欄位。PID 換代也回 `stopped`，身分無法驗證則回 `unavailable`。system unit 接受根目錄及多層 slice，排除經過其他 service、scope 或 user manager 的同名 unit。定向測試涵蓋 cgroup v1、v2 及不同 UID。[快照判定](crates/sw-pal/src/proc_scan/stop_probe.rs:127)、[unit 歸屬](crates/sw-cli/src/commands/service_cmd.rs:615)
2. **W4 通過**　產品仍依原有順序呼叫監管器，成功回 0、失敗回 2。定向測試確認失敗案例只送一次 `systemctl stop`，沒有增加查詢、重試或等待。`bc92e28a1` 將 F4 測試等待隔離子行程退出的上限由 10 秒改為 30 秒，RPC 期限與正常退出碼 0 的斷言均保留。原 10 秒壓測紀錄有 20 輪、每輪 4 份，共 80 份通過；先前逾時的根因仍未確定。[停止呼叫與結束碼](crates/sw-cli/src/commands/service_cmd.rs:591)、[F4 退出斷言](crates/sw-daemon/tests/daemon_log.rs:1281)、[壓測紀錄](/tmp/sw.wx4NnB/f4-stress.log)

**V053-bc92e28-1 [Low]**　檔案層的 `#![cfg(feature = "test-fakes")]` 一併排除了純文件測試 `w5_recovery_documents_separate_stall_from_stuck_stop`。用預設 feature 精確點名該測試，預期執行 1 項，實際為 `0 passed` 且結束碼為 0。該測試只用 `include_str!` 與字串斷言，本身不需要假 `/proc`。將 W5 移到無 feature 條件的測試模組，保留需要假資料之測試的條件即可。依本項收斂標準列 Low。[整檔條件](crates/sw-cli/tests/stop_diagnostics.rs:2)、[W5 斷言](crates/sw-cli/tests/stop_diagnostics.rs:213)

**實跑命令與最後一行**　以下命令均經 `~/b-log/rust-refactor/exec/v053/bin/light-slot` 依序執行，`CARGO_TARGET_DIR` 為 `~/.cache/serialwrap-cargo/solrev-v053-v053-docs-target`。

| 命令 | 測試結果最後一行 |
|---|---|
| `cargo test --locked -p sw-pal --features test-fakes --lib stop_probe` | `test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 138 filtered out; finished in 0.00s` |
| `cargo test --locked -p sw-cli --features test-fakes,sw-pal/test-fakes --test mgmt_daemon --test stop_diagnostics` | `mgmt_daemon`：`test result: ok. 72 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s`<br>`stop_diagnostics`：`test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s` |
| `cargo test --locked -p sw-daemon --features test-fakes --test daemon_log f4_full_stderr_pipe_command_submit_replies_and_daemon_stop_completes -- --exact` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 25 filtered out; finished in 18.08s` |
| `cargo test --locked -p sw-cli --test stop_diagnostics w5_recovery_documents_separate_stall_from_stuck_stop -- --exact` | `test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s` |

本輪差異沒有新增或修改 Python 測試檔。以上為 Linux 實跑，未執行原生 Windows 測試。**指定模型簽核仍缺**：透過 pi 分別呼叫 `openai/gpt-6.2-astra`、`anthropic/claude-fable-5-2`，兩個 API 均因額度不足退出，未產生審查結果。下方結論僅反映本次唯讀審查按 A／B 嚴重度所得的程式判定。

## 既有碼待辦（不計入結論）

`doctor` 的 `single_daemon` 在列舉後只保留 PID，再以 `stop_probe(pid)` 讀取狀態。若原 daemon 已退出、PID 在兩步之間被重用，而新行程恰為 D 且有 pending SIGKILL，就可能把新行程列為卡住的 daemon。這條路徑在 `91aeaffef` 已存在，本輪未改動；屬靜態反例，未實跑 PID 重用。[doctor 的列舉與二次探測](crates/sw-cli/src/doctor_cmd.rs:1171)

## 對裁決的異議（不計入結論）

無。

結論：可放行