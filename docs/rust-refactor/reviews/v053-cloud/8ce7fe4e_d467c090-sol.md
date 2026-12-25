> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-704e7b6-1 | High | 已修 `5e0a8b8d` | 0 | `io_worker` 的 `< 50 ms` 斷言未動。 |
| V053-704e7b6-2 | Medium | 依裁決不處理 | 0 | 同 SHA 的 Windows 四批及跨平台聯集由編排者取得；本輪不宣稱已量到。 |
| V053-704e7b6-3 | Medium | 已修 `755e03a8` | 0 | Windows 的 `rust-2-dev` 與 `state_schema` 前置未動。 |
| V053-704e7b6-4 | Medium | 已修 `5e0a8b8d` | 0 | 同機 Python、`-X utf8` 與位元組比對未動。 |
| V053-704e7b6-5 | Medium | 已修 `5e0a8b8d` | 0 | WAL 索引失效與 detach 斷言未動。 |
| V053-704e7b6-6 | Medium | 已修 `5e0a8b8d` | 0 | alias 衝突回滾斷言未動。 |
| V053-704e7b6-7 | Medium | 已修 `5e0a8b8d` | 0 | INFO 捨棄、WARNING 保留的斷言未動。 |
| V053-704e7b6-8 | Medium | 已修 `5e0a8b8d` | 0 | 預設 `warn` 寫入記錄檔的斷言未動。 |
| V053-704e7b6-9 | Low | 已修 `bccc0d1f` | 0 | 仍只在真逾時且兩條管線皆完整讀至 EOF、無輸出時重試；定向測試通過。 |
| V053-704e7b6-10 | Low | 已修 `7afe8263` | 0 | 假裝置讀空、逾時報錯與 join 的處理未動。 |
| V053-704e7b6-11 | Low | 已修 `e4151c99` | 0 | 插樁、相依最佳化與 Windows 分批設定未動。 |
| V053-704e7b6-12 | Low | 已修 `7a12d780` | 0 | `runner.py:603` 只把 `None` 視為未指定；空字串及全空白的回歸案例通過。 |
| V053-3391ac5-1 | Medium | 已修 `4a8128f4` | 0 | 正式建置仍使用 `build_invocation` 產生的命令與環境。 |
| V053-3391ac5-2 | Low | 已修 `4a8128f4` | 0 | `v053_convergence` 預設 900 秒未動。 |
| V053-3391ac5-3 | Low | 已修 `4a8128f4` | 0 | wrapper 插樁旗標來源未動。 |
| V053-3391ac5-4 | Low | 已修 `7afe8263` | 0 | 固定 golden 與主機相關路徑的比對仍分開。 |
| V053-3391ac5-5 | Low | 已修 `4a8128f4` | 0 | Windows `py/python.exe` 僅供雜湊核對的限制未動。 |
| **V053-e4151c9-1** | **Medium** | **已修 `d030a79d`** | **0** | `DropAtUart` 在同一個 READY 測試台保留 `push_input`，由假 UART 丟棄 `f`。回歸案例同時要求 READY 握手 TX 非零、`enqueued_bytes > 0`、`flood_tx_bytes == 0`，且判定必須因「已入列但未送達」失敗。未手改觀測值。 |
| V053-e4151c9-2 | Medium | 已修 `bccc0d1f` | 0 | runner 的 `--show-output` 接線未動。 |
| V053-e4151c9-3 | Medium | 已修 `bccc0d1f` | 0 | 真逾時仍依兩條管線的讀取結果分類，不從 `TIMEOUT` 字串推斷。 |
| V053-e4151c9-4 | Medium | 已修 `bccc0d1f` | 0 | 含 `O'Brien` 的路徑仍與同機 Python 完整比對。 |
| V053-e4151c9-5 | High | 已修 `bccc0d1f` | 0 | 預設 900 秒、顯式 4000 秒的案例未動；所在 Python 測試檔已實跑。 |
| V053-e4151c9-6 | Medium | 已修 `bccc0d1f` | 0 | T9 實跑觀測到 `data=1024`、`pending=64`，滿載後 hub 再完成兩輪；精確斷言保留。 |
| V053-04c1eff-1 | Medium | 依裁決不處理 | 0 | `framing.rs:62–63` 仍記載 2 秒加最多一次 100 ms 輪詢；未放寬容差。 |
| V053-04c1eff-2 | Medium | 已修 `9afab8ea` | 0 | S1、S4 的真連線背壓、EOF／重設、完整長度及後續 ping 斷言未動。 |
| V053-04c1eff-3 | High | 已修 `f6e4bdfb` | 0 | 正常退出仍須兩條管線皆完整才回 `Exited`；不完整則回 `PipeReadFailed`。定向測試通過。 |
| V053-04c1eff-4 | Medium | 已修 `f6e4bdfb` | 0 | 路徑錯誤的完整 Python oracle 未動。 |
| V053-04c1eff-5 | Medium | 已修 `f6e4bdfb` | 0 | 5 秒 route 期限及步驟標籤保留；本機通過不等於已定位舊 Windows 停滯。 |
| V053-04c1eff-6 | Medium | 已修 `f6e4bdfb` | 0 | 逾時從 flush 後的閘門起算，閘門前提也有獨立斷言。 |
| V053-f6e4bdf-1 | Medium | 已修 `57dcead4` | 0 | `rpc_transport.rs:224、235` 分別驗證可寫、逾時後都不二次 send；兩支皆通過，真 TCP 案例保留。 |
| V053-f6e4bdf-2 | Medium | 已修 `da280596` | 0 | `handoff_cli.rs:1031` 的專屬閘門、真逾時及預期管線輸出檢查保留，實跑通過。 |
| V053-f6e4bdf-3 | Medium | 已修 `da280596` | 0 | `handoff_cli.rs:1192` 的後代持有 stderr、釋放前 `PipeReadFailed` 與退出碼 0 檢查保留，實跑通過。 |
| V053-f6e4bdf-4 | Medium | 已修 `ccc5f7fa` | 0 | `session_manager.rs:1263–1265` 保留 `timeout_s: 2.0`／5 秒 route 原組合；七個步驟皆有起訖，`post-login-probe` 實測 `2.057682883s`。 |
| **V053-8ce7fe4-1** | **Medium** | **已修 `d030a79d`** | **0** | `PauseBeforeSubmit` 先扣住已開始的按鍵寫入；測試等到暫停事件才送 `GetState`，在放行前取回 `READY` 並確認 TX 未增加，放行後再驗證該鍵的 TX 與回顯。T9 實跑 **10/10**，不再以按鍵間隙的回應充數。 |

## B 新發現

1. **逐項裁決：符合。** 已讀 `brief-a4-fin.md`，執行 `git log --stat 8ce7fe4e..d467c090` 並逐一 `git show`。共兩個 commit、無 merge：`d030a79d` 改測試與 `test-fakes` 假 UART；`d467c090` 只補 changelog。表中空 shard、RPC 停止上限、可寫與逾時分測、兩項子行程交握、原 attach profile 均保留；本輪兩個缺口的修正見 A 表。未發現正式產品行為改變或產品測試假通過。
2. **略過與門檻：未放寬。** 無新增 `ignore`、skip、binary 排除，未動凍結鎖或覆蓋率分母。一般 CI 仍要求按鍵 `p99 < 10 ms`、洪流控制要求 `p99 ≤ 20 ms`。兩種模式都取得 500 筆按鍵樣本；一般模式按鍵 p99 為 **1.338 ms**，T9 判定分支為 **1.343 ms**。後者以環境變數切換，**不是 LLVM 插樁量測**。

**V053-d467c09-1 [Low] `crates/sw-core/tests/console_echo_latency.rs:450–462` — 負對照的準備步驟失敗時，假 UART writer 可能未被放行。** `wait_paused` 成功後，`after_held()` 先於 `release_pause()` 執行。若負對照等不到 actor 進入 `Request`，其 `expect` 會 panic；此時 writer 已停在 `do_pause`，而該等待沒有自行逾時。結果是原本已紅的測試可能再留下卡住的測試執行緒及收尾逾時，**不會讓產品測試假通過**。修法：暫停成立後立即建立在 `Drop` 時放行的 guard；正常路徑仍在取完 `tx_at_reply` 後才放行，避免改變重疊判準。

### 定向實跑

審查者：`gpt-6.2-astra`（pi API）。`$L` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`；Cargo 使用指定的 `CARGO_TARGET_DIR`。測試依序執行。本輪沒有新增或修改 Python 測試檔，仍實跑 brief 指定的 coverage 測試與 changelog 測試，未停用 `conftest.py`。

| 實際命令 | 最後結果行 |
|---|---|
| `$L cargo test -p sw-core --features test-fakes --test console_echo_latency -- --show-output` | `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.48s` |
| `SW_COVERAGE_INSTRUMENTED=1 $L cargo test -p sw-core --features test-fakes --test console_echo_latency -- --show-output` | `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.60s` |
| `PYTHONDONTWRITEBYTECODE=1 $L python3 -m pytest -q tests/test_rust_coverage_v053.py tests/test_changelog_fragments.py -p no:cacheprovider` | `224 passed in 1.32s` |
| `$L cargo test -p sw-pal --features test-fakes --lib` | `test result: ok. 74 passed; 0 failed; 4 ignored; 0 measured; 0 filtered out; finished in 0.12s`（4 支均為既有 `cap:posix_pty`） |
| `$L cargo test -p sw-daemon --features test-fakes --test handoff_stop host_windows_task -- --show-output` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 24 filtered out; finished in 3.64s` |
| `$L cargo test -p sw-core --features test-fakes --test session_manager session_attach_paths -- --show-output` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 153 filtered out; finished in 3.24s` |
| `$L cargo check -p sw-pal -p sw-daemon -p sw-core --features test-fakes --tests --target x86_64-pc-windows-gnu` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 19.51s`` |
| `python3 -m tools.contracts check` | `ok: True`（取結果 JSON 的 `ok` 欄） |
| `python3 scripts/rust/check_cfg_boundary.py` | 無輸出，退出碼 `0` |
| `python3 -m policy_check --repo .` | `133 code(s) across 2 namespace(s) documented.`；摘要 `fail: 0`、`warn: 2` |

另核對實作者 `a4-fin/round-2.pi-claude.jsonl` 的突變紅燈：洪流取樣誤接入列計數時，入列後遺失案例失敗；提前放行時，在途案例以 `tx 24→25` 失敗。本輪未修改工作樹重做突變。審查前後皆為乾淨的 detached `d467c090`；未跑完整 pytest、workspace、Docker、bundle 或原生 Windows，不把交叉編譯算作 Windows 執行證據。

## 既有碼待辦（不計入結論）

沿用前輪兩項：Windows 真 TCP 測試 `listener_windows.rs:343–382` 可能因 drainer 先獲排程、合法走快路徑而假紅；`docs/rust-coverage-v053.md` 的 100% 說明尚待與擁有者 95% 工作線同步。兩者均非本輪引入。

## 對裁決的異議（不計入結論）

無。

**REMAINING：**無擋放行項目。`V053-d467c09-1` 列入 Low 待辦；同 SHA 的 Windows 覆蓋率證據依裁決由編排者取得。

結論：可放行