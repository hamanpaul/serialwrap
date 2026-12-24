> 審查者：agy gemini-4-neon-xhigh（codex 額度用完期間代理，2026-12-24 編排者依額度調派）

I've finished the static code review of `1effd717..a9924c5a` and started the targeted verification tests (`sw-core` `daemon_log`/`daemon_log_cost`, `tools.contracts check`, and `policy_check`). Waiting for them to complete before running the remaining verification suites.
`sw-core` `daemon_log` (33 passed) and `daemon_log_cost` (4 passed), `tools.contracts check`, and `policy_check` have all passed. Now running `sw-daemon`, `sw-pal`, `sw-cli` targeted tests, `test_contracts_keep_baseline.py`, and `check_cfg_boundary.py`.
`sw-daemon` (`daemon_log`, `dispatch`, `daemon_process`), `sw-pal` (`diag::tests`), `sw-cli` (`daemon_log_cli`), `test_contracts_keep_baseline.py`, and `check_cfg_boundary.py` all passed. Now running the remaining `sw-core` session/actor regression suites and the Windows cross-compilation check.
`sw-core` session/actor suites (all 10 test binaries, 0 failed) and the Windows cross-compilation check (`x86_64-pc-windows-gnu`) have passed with a clean working tree. Waiting for the `sw-cli --all-features` verification run to finish before writing the final review report.
> 審查者：agy Gemini 4 Neon (XHigh)（非實作者、唯讀增量審查）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-1effd71-1 | High | 已修 `d6158f3b` | 0 | [daemon_main.rs](file://crates/sw-daemon/src/daemon_main.rs#L809-L885) 的 `check_backend_env()` 改回傳 `RedactedError`，透過 `backend_env_error()` → `startup_error_redacted()` → `daemon_log::fatal()` 保留 L1 原樣 stderr，記錄檔僅留變數名與錯誤類別（DEVICE／LOCK／RPC 三出口，[#L1414-L1417](file://crates/sw-daemon/src/daemon_main.rs#L1414-L1417)、[#L1433-L1436](file://crates/sw-daemon/src/daemon_main.rs#L1433-L1436)、[#L1546-L1553](file://crates/sw-daemon/src/daemon_main.rs#L1546-L1553)）；同類外洩並補齊 `parse_endpoint`（[#L1421-L1432](file://crates/sw-daemon/src/daemon_main.rs#L1421-L1432)）、`load_profiles`（[#L1400-L1408](file://crates/sw-daemon/src/daemon_main.rs#L1400-L1408)）與 `write_endpoint`（[#L1826-L1886](file://crates/sw-daemon/src/daemon_main.rs#L1826-L1886)）之 YAML 錯誤遮蔽。5 支 L6 行程測試實跑通過。 |
| V053-1effd71-2 | Medium | 已修 `d6158f3b` | 0 | [daemon_log.rs](file://crates/sw-core/src/daemon_log.rs#L285-L526) 將開檔、輪替與寫入移至延遲建立的單一 `daemon-log` 執行緒；呼叫端只格式化並投入 1 MiB 有界佇列（INFO／DEBUG 上限 768 KiB，保留 256 KiB 給 WARNING 以上），佇列滿／建執行緒失敗／I/O 失敗合計透過 `noticed` 僅於 stderr 提示一次且不阻塞呼叫端。[InstanceLockHold](file://crates/sw-daemon/src/daemon_main.rs#L1227-L1254) 於釋放實例鎖前先 `forbid_rotation()` 並 `flush(2s)`，`run()` 結束前再 `flush(2s)`。輪替停住、寫檔停住（RPC／RX／actor 前進）、佇列滿、flush 上限與停止輪替 6 支回歸測試皆實跑通過。 |
| V053-1effd71-3 | Medium | 已修 `d6158f3b`（其餘依裁決不處理） | 0 | **已修部分**：[diag.rs](file://crates/sw-pal/src/diag.rs#L15-L45) 新增上限 16 行的 `EARLY` 緩衝與 `take_early_lines()`，[lib.rs](file://crates/sw-pal/src/lib.rs#L299-L304)（`SERIALWRAP_CONSOLE_BACKEND`）與 [daemon_main.rs](file://crates/sw-daemon/src/daemon_main.rs#L1328-L1336)（`SERIALWRAP_SERIAL_BACKEND`）改經 `warn_line_with_file_text` 保留原樣 stderr 並暫存不含原值的記錄檔文字，由 [install_daemon_log](file://crates/sw-daemon/src/daemon_main.rs#L1270-L1294) 補寫；`ensure_runtime_dirs` 失敗（[#L1367-L1377](file://crates/sw-daemon/src/daemon_main.rs#L1367-L1377)）於 `STATE_DIR` 可用時亦安裝記錄檔並記錄失敗目錄角色與原因。相關測試已實跑通過。**未做部分**：記錄檔安裝前即退出時的啟動器診斷，依編排者裁決 L10 改由後續 commit 處理，本輪依裁決不處理。 |
| V053-1effd71-4 | Medium | 已修 `f33ceeb4` | 0 | [log_session_changes](file://crates/sw-core/src/daemon_log.rs#L788-L808) 在 `!enabled(Level::Debug)` 時先將 `after.reprobe_at` 與 `after.reprobe_attempts` 對齊 `before`，使僅重探變動時於 `session_change_records` 入口直接回傳空 `Vec`（0 格式化、0 記憶體配置）。已實跑 `l7_info_level_reprobe_change_does_not_format_or_allocate` 通過。 |
| V053-1effd71-5 | Medium | 已修 `f33ceeb4` | 0 | [actor.rs](file://crates/sw-core/src/actor.rs#L610-L611) 改以 `log_last: Option<SessionLogView>` 保存上次已記錄視圖，並在每次事件分派前後（[#L975-L977](file://crates/sw-core/src/actor.rs#L975-L977)、[#L1105-L1107](file://crates/sw-core/src/actor.rs#L1105-L1107)）各比對一次並更新 [log_view_changes](file://crates/sw-core/src/session_core/log_view.rs#L27-L39)，使 `quiet` 與 `boot_evidence` 無 RX 自然到期時，由下一個事件（最遲 1 s `Tick`）記錄一次 `action=exit`。2 支回歸測試已實跑通過。 |

## B 新發現

審查範圍為 `1effd717..a9924c5a`，共 5 筆提交（`13b13233`、`f33ceeb4`、`d6158f3b`、`93f691dc`、`a9924c5a`）、無 merge commit。HEAD 確認為 `a9924c5a7cb3f8c3309b09548cdd76eefbf691ac`；審查前後 `git status --short` 皆乾淨。

### 審查清單逐點核對

| 清單項目 | 結果與依據 |
|---|---|
| 0．登記範圍 | 依裁決排除，待登記項目維持列於「既有碼待辦」。契約 [daemon_logging.yaml](file://contracts/daemon_logging.yaml#L403-L485) 與基線測試 `tests/test_contracts_keep_baseline.py` 皆通過。 |
| 1．L6 內容 | **通過**。逐一追查本輪與相關記錄點：[daemon_main.rs](file://crates/sw-daemon/src/daemon_main.rs#L809-L885)（`RedactedError`、`check_backend_env`、`ConfigError::Yaml`）、[#L1328-L1336](file://crates/sw-daemon/src/daemon_main.rs#L1328-L1336)（`SERIAL_BACKEND_WARNING_FILE_TEXT`）、[#L1367-L1377](file://crates/sw-daemon/src/daemon_main.rs#L1367-L1377)（`ensure_runtime_dirs` 僅含目錄角色與 OS 錯誤碼訊息）、[#L1400-L1436](file://crates/sw-daemon/src/daemon_main.rs#L1400-L1436)（profile YAML、DEVICE／LOCK backend、endpoint）、[#L1546-L1553](file://crates/sw-daemon/src/daemon_main.rs#L1546-L1553)（RPC backend）、[#L1826-L1886](file://crates/sw-daemon/src/daemon_main.rs#L1826-L1886)（`write_endpoint`）；並核對 [config_types.rs](file://crates/sw-proto/src/config_types.rs#L298-L403) 的 `ConfigError::Value` 均為靜態中文訊息、[pycompat.rs](file://crates/sw-proto/src/pycompat.rs#L123-L140) 的 `UnicodeDecodeError` 僅含單一位元組 hex 與位置、[console_mux.rs](file://crates/sw-pal/src/console_mux.rs#L88-L90) 與 [serial.rs](file://crates/sw-pal/src/serial.rs#L11-L13) 之記錄檔常數皆不含環境變數值。所有記錄點無帳密、命令內容、UART 資料或非法環境變數值外洩。 |
| 2．L1 預設輸出 | **通過**。預設等級下 `dlog!` 全部停用；[fatal](file://crates/sw-core/src/daemon_log.rs#L216-L222) 先等記錄檔（上限 1 s）再寫原樣 `stderr_text`，確保磁碟不可寫時的一次提示排在失敗原因／traceback 之前且正常情境下 stderr 與改版前逐位元組相同；allowlist 拒絕於 [daemon_main.rs](file://crates/sw-daemon/src/daemon_main.rs#L1349-L1352) 早於目錄建立與 `install_daemon_log`（維持 SC-19 零副作用）。 |
| 3．L3 寫檔執行緒與輪替 | **通過**。逐項核對編排者要求之四點：① **佇列滿丟棄規則**：[daemon_log.rs](file://crates/sw-core/src/daemon_log.rs#L35-L42) 與 [#L386-L416](file://crates/sw-core/src/daemon_log.rs#L386-L416) 設總額 1 MiB、INFO／DEBUG 上限 768 KiB（保留 256 KiB 給 WARNING 以上），滿額時丟棄新記錄、於鎖外 `notify`（總計一次），佇列清空且容量超過 64 時釋放容量；② **停止等待與實例鎖順序**：[InstanceLockHold](file://crates/sw-daemon/src/daemon_main.rs#L1227-L1254)（含 `release()` 與 panic unwind 之 `Drop`）在釋放實例鎖前先 `forbid_rotation()` 並 `flush(2s)`，[run()](file://crates/sw-daemon/src/daemon_main.rs#L1257-L1265) 於行程結束前再 `flush(2s)`（已與 [serialwrap-spec.md](file://docs/serialwrap-spec.md#L700-L701) 及 [daemon_logging.yaml](file://contracts/daemon_logging.yaml#L425) 一致）；③ **fork／執行緒建立失敗**：`spawn_writer()` 失敗設 `Writer::Gone`、於鎖外提示一次，後續送出與 `flush()` 立即返回不阻塞；`daemon-log` 寫入期間不持佇列鎖，`catch_unwind`＋`WriterGone` 確保例外不導致 `flush()` 死鎖或 panic hook 遞迴持鎖；行程內唯一 `fork` 路徑為事件 handler [handler_posix.rs](file://crates/sw-pal/src/process/handler_posix.rs#L191-L198)，其 `pre_exec` 不呼叫記錄器且對 fd ≥ 3 標記 `CLOEXEC`；④ **輪替與寫入交錯**：單一寫檔執行緒依序執行 `append()`（[#L564-L585](file://crates/sw-core/src/daemon_log.rs#L564-L585)），同行程多執行緒不交錯、輪替先關 handle 再 `replace` 後重開，且未持鎖前／釋鎖前皆禁止輪替。 |
| 4．指定驗收實跑 | **全部通過**。本輪 diff 無新增或修改 Python 測試檔；因更動 [daemon_logging.yaml](file://contracts/daemon_logging.yaml) 另補跑 `tests/test_contracts_keep_baseline.py` 與 `check_cfg_boundary.py`。 |

### 實跑命令與最後結果行

所有 Cargo 驗收皆使用 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-171-daemon-log-target`、`CARGO_INCREMENTAL=0`；小測試依序走 `light-slot`（`CARGO_BUILD_JOBS=4`），整 crate 測試與 Windows 交叉檢查走 `heavy-slot serialwrap-v053 nice -n 10`（`CARGO_BUILD_JOBS=6`）。

| 實際命令 | 最後結果行 |
|---|---|
| `light-slot cargo test --locked -p sw-core --features test-fakes --test daemon_log --test daemon_log_cost` | `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.27s`（`daemon_log` 33 passed、`daemon_log_cost` 4 passed） |
| `light-slot cargo test --locked -p sw-core --features test-fakes --test session_core --test session_manager --test login_quiet` | `test result: ok. 152 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.63s`（`login_quiet` 41、`session_core` 90、`session_manager` 152 passed） |
| `light-slot cargo test --locked -p sw-core --features test-fakes --test session_core_login --test session_core_login_retention --test session_core_quiet_p7` | `test result: ok. 21 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.77s`（12 + 13 + 21 passed） |
| `light-slot cargo test --locked -p sw-core --features test-fakes --test session_core_console --test session_core_login_exc_p7 --test session_core_lease` | `test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s`（37 + 78 + 8 passed） |
| `light-slot cargo test --locked -p sw-core --features test-fakes --test session_core_reprobe_p7` | `test result: ok. 29 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.14s` |
| `light-slot cargo test --locked -p sw-daemon --all-features --test daemon_log --test dispatch --test daemon_process` | `test result: ok. 242 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 13.27s`（`daemon_log` 23 passed、`daemon_process` 54 passed / 1 ignored、`dispatch` 242 passed / 1 ignored） |
| `light-slot cargo test --locked -p sw-pal --features test-fakes --lib diag::tests` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 62 filtered out; finished in 0.00s` |
| `light-slot cargo test --locked -p sw-cli --all-features --test daemon_log_cli` | `test result: ok. 11 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s` |
| `heavy-slot serialwrap-v053 nice -n 10 cargo test --locked -p sw-cli --all-features` | `test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`（最後為 doc-tests；合計 906 passed、0 failed、4 ignored，exit 0） |
| `heavy-slot serialwrap-v053 nice -n 10 cargo check --locked --target x86_64-pc-windows-gnu --workspace --all-features` | `Finished dev profile [unoptimized + debuginfo] target(s) in 4.75s` |
| `light-slot python3 -B -m pytest -q tests/test_contracts_keep_baseline.py` | `11 passed in 0.71s` |
| `python3 -B scripts/rust/check_cfg_boundary.py` | 無輸出，exit 0 |
| `python3 -B -m tools.contracts check` | 最後一行 JSON：`findings=[]`、`ok=true`，exit 0 |
| `python3 -B -m policy_check --repo .` | `133 code(s) across 2 namespace(s) documented.`（25 pass／0 fail／2 warn，exit 0） |

註：`sw-daemon` 的 2 個與 `sw-cli` 的 4 個 `ignored` 皆為既有互動桌面／Windows／bundle 能力測試，不計為通過；Windows 僅做交叉編譯檢查，未宣稱原生執行通過；`policy_check` 為無 PR context 檢查。

NO FINDINGS

## 既有碼待辦（不計入結論）

- 依裁決由編排者整合登記：
  - 本項新增的 `sw-core`（`daemon_log`、`daemon_log_cost`）、`sw-daemon`（`daemon_log`）、`sw-cli`（`daemon_log_cli`）與 `sw-pal`（`diag::tests`）測試節點之 `coverage_map`／L1 必要集合承接。
  - 若配置新行為變更編號，同步指定的三支 BC／universe／coverage 鎖定測試。
- [daemon_log.rs](file://crates/sw-core/src/daemon_log.rs#L588-L600) 的 `FileSink::open()`（第 1 輪 `cdc96c9d` 引入，本輪僅更名）：記錄檔不存在時以 `atomic_write(path, b"", Some(0o600))` 寫空暫存檔再 `rename` 覆蓋目標；若兩個 `serialwrapd` 行程同時首次開檔（或在持鎖行程輪替 `replace` 後、`open` 前的短暫視窗有另一行程並發開檔），後者的 `rename` 可能覆蓋前者剛建立並開啟的 `serialwrapd.log`（POSIX 下前者續寫至已 unlink 的 inode，Windows 下 `MoveFileExW` 可能因目標開啟失敗）。後續可評估在 `FsOps` 提供 `create_new`（`O_CREAT | O_EXCL`）或原子權限建立的 append 開檔介面消除此 TOCTOU 視窗。
- 記錄檔安裝前即退出之啟動器診斷（L10）：待後續 commit 依裁決實作。
- 寫 stderr 仍為同步寫入（既有行為，本輪僅非同步化記錄檔寫入）。
- `policy_check` 的 R-19、R-22 既有警告（非本輪變更來源）。

## 對裁決的異議（不計入結論）

無。

結論：可放行
