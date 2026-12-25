> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-704e7b6-1 | High | 已修 `5e0a8b8d` | 0 | `io_worker` 的 `< 50 ms` 斷言未動。 |
| V053-704e7b6-2 | Medium | 未修 | 4 | 可核對的兩份 Windows artifact 分屬 `3391ac5a`、`e4151c99`；沒有 `f6e4bdfb` 的四批及合併全綠證據，也沒有該 SHA 的逐 crate 聯集數字。 |
| V053-704e7b6-3 | Medium | 已修 `755e03a8` | 0 | Windows 的 `rust-2-dev` 與 `state_schema` 前置未動。 |
| V053-704e7b6-4 | Medium | 已修 `5e0a8b8d` | 0 | 同機 Python、`-X utf8` 與明確位元組輸出的 oracle 保留。 |
| V053-704e7b6-5 | Medium | 已修 `5e0a8b8d` | 0 | WAL 索引失效及 detach 斷言未動。 |
| V053-704e7b6-6 | Medium | 已修 `5e0a8b8d` | 0 | alias 衝突回滾斷言保留。 |
| V053-704e7b6-7 | Medium | 已修 `5e0a8b8d` | 0 | INFO 捨棄、WARNING 保留的斷言未動。 |
| V053-704e7b6-8 | Medium | 已修 `5e0a8b8d` | 0 | 預設 `warn` 寫入 file sink 的斷言未動。 |
| V053-704e7b6-9 | Low | 已修 `bccc0d1f` | 0 | 逾時分支仍須確認兩條管線均已讀至 EOF 且為空才重試。 |
| V053-704e7b6-10 | Low | 已修 `7afe8263` | 0 | 假裝置讀空、逾時報錯及 join 的修正未動。 |
| V053-704e7b6-11 | Low | 已修 `e4151c99` | 0 | 插樁、相依最佳化及 Windows 分批說明未動。 |
| V053-704e7b6-12 | Low | 未修 | 4 | `scripts/rust/coverage_v053/runner.py:603` 仍將顯式 `--shard ''` 當成未指定。 |
| V053-3391ac5-1 | Medium | 已修 `4a8128f4` | 0 | 正式建置仍使用 `build_invocation` 產生的命令及環境。 |
| V053-3391ac5-2 | Low | 已修 `4a8128f4` | 0 | `v053_convergence` 預設 900 秒未動。 |
| V053-3391ac5-3 | Low | 已修 `4a8128f4` | 0 | wrapper 的插樁旗標來源未動。 |
| V053-3391ac5-4 | Low | 已修 `7afe8263` | 0 | 固定 golden 與因主機而異的路徑比對仍分開，沒有條件略過。 |
| V053-3391ac5-5 | Low | 已修 `4a8128f4` | 0 | Windows `py/python.exe` 僅供雜湊核對的限制未動。 |
| V053-e4151c9-1 | Medium | 未修 | 2 | `console_echo_latency.rs:533–542` 仍從另一個沒有洪流的 rig 取零，並非在同一個已 READY、已 enqueue 的 rig 丟棄 `f`。只改壞正式取樣，這個負對照仍不會紅。 |
| V053-e4151c9-2 | Medium | 已修 `bccc0d1f` | 0 | runner 的 `--show-output` 接線未動；不把它當成本次 Windows 量測。 |
| V053-e4151c9-3 | Medium | 已修 `bccc0d1f` | 0 | 真正逾時時，分類仍使用兩條管線的讀取結果，而非從 `TIMEOUT` 字串猜測。 |
| V053-e4151c9-4 | Medium | 已修 `bccc0d1f` | 0 | 含 `O'Brien` 的路徑仍與同機 Python 完整比對；本輪亦以含雙引號的暫存根實跑通過。 |
| V053-e4151c9-5 | High | 已修 `bccc0d1f` | 0 | `900 → 900` 與顯式 `4000 → 4000` 的案例未動；相關 Python 測試檔實跑通過。 |
| V053-e4151c9-6 | Medium | 已修 `bccc0d1f` | 0 | 洪流達上限後再觀察兩輪 hub，以及最終 `data`、`pending` 的精確斷言均未動。 |
| V053-04c1eff-1 | Medium | 未修 | 1 | `9afab8ea` **已修越期重送，未修到期關線**。`listener_windows.rs:222–224` 仍從當下另給完整 100 ms：若停止後 `1.99s` 進入 poll、對端持續不讀，傳送不會再發起，但 framing 約到 `2.09s` 才能關線。應以停止的剩餘預算限制 poll，不是再放寬測試容差。 |
| V053-04c1eff-2 | Medium | 已修 `9afab8ea` | 0 | S1、S4 都等真實 accepted stream 的寫入背壓事件。S1 不再接受讀取逾時當 EOF；S4 停讀後驗完整長度及同連線 ping。 |
| V053-04c1eff-3 | High | 已修 `f6e4bdfb` | 0 | 正常退出後，兩條管線都為 `Ok(Ok(bytes))` 才能得到 `Exited`；其餘為 `PipeReadFailed`，不重試。下方第 3 項是新測試的問題，不是分類器倒退。 |
| V053-04c1eff-4 | Medium | 已修 `f6e4bdfb` | 0 | 已移除外層引號斷言，未移除完整 oracle。前輪會假紅的 `TMPDIR` 實跑已綠。 |
| V053-04c1eff-5 | Medium | 已修 `f6e4bdfb` | 0 | 送入 `route` 的期限已恢復為 5 秒；兩個測試台 `release_rx` 等待獨立使用安全網，七個 attach 有起訖標籤。此狀態指原先放大 RPC 期限的問題已修，**不是** Windows 停滯已定位；本輪另改 profile 輸入，見 B。 |
| V053-04c1eff-6 | Medium | 已修 `f6e4bdfb` | 0 | 在閘門正常建立時，1.5 秒確實從子行程 flush 後才起算，解決慢啟動被誤判為純逾時的原問題。但閘門建立失敗也能綠，已獨立重現，見 B。 |

## B 新發現

審查者：`gpt-6.2-astra`（pi API）。已執行 `git log --stat 04c1effd..f6e4bdfb` 並逐一 `git show 9afab8ea`、`git show f6e4bdfb`。共兩個 commit，無 merge；審查前後均為乾淨的 detached HEAD。

### 1．S1～S4 的先紅證據與停止行為

| 情況 | 核對結果 |
|---|---|
| S1：每 50 ms 讀 512 KiB | 有舊 framing 的紅燈：耗時 `4.412207145s` 且送完整筆。HEAD 同案例通過。 |
| S1：完全不讀／正常讀 | 完全不讀已驗證「寫入先遇背壓，再 stop，最後 EOF／重設」；正常讀仍驗完整回應。兩者是有用的防回歸，但不是移除本輪 Windows 修正後必紅的 Linux 證據。 |
| S2：正在回 `daemon.stop` | 每寫 4 bytes 的替身在第一段後觸發 stop，最後逐字比對完整回應；真 TCP 的並行一般回應也通過。可擋「見 stop 立即截斷」，不是本輪 PAL 變更的先紅證據。 |
| S3：Windows 阻塞傳送 | 正式 accept 確實使用非阻塞 wrapper；等待可寫後不再直接 send。舊 Windows log 有 `stop 未收斂（5.0020301s）`。HEAD 只有交叉編譯；新增 Windows 測試不能保證舊碼會紅，見 finding 1。精確關線期限亦未滿足，見 A。 |
| S4：未停止的慢讀與吞吐 | 本機收到背壓後停讀 2.4 秒，完整收到 48 MiB 及後續 ping。已核對實作者突變執行的原始測試輸出：改為阻塞超過兩秒就截斷時，該案例為 `0 passed; 1 failed`。本次快讀為 `756.983219ms`；這是單次 Linux 觀測，不能證明 Windows 前後吞吐相同。 |

本輪 Linux 實跑未見正常回應遭截斷；靜態檢查也未見 Windows 改回無限期阻塞 send。這兩項均不能替代 Windows 原生的停止時限驗收。

### 2．五支 Windows 紅燈的歸因

核對 `chain-cov/a4-win2/{51724412772,51765090270}/` 的 `meta.json`、`run.tsv` 與失敗 log。前次為 `3391ac5a`，後次為 `e4151c99`，皆非本次 HEAD。

| Binary | 前次 → 後次 | 證據能支持的結論 |
|---|---|---|
| `sw_proto` | `1482.2s` 通過 → `2401.1s` 逾時 | 窮舉確有長尾；未證明 Windows 為何跨過 2400 秒，也未證明本版已消除逾時。 |
| `command_exec` | `105.8s` 通過 → `902.5s` 逾時 | 有多支長時間未結束；沒有等待事件證據可歸因為主機停滯或產品死鎖。 |
| `drain_release_e2e` | `34.4s` 通過 → `217.0s` 失敗 | `ActorRig 收尾逾時` 反覆出現在 `flood 未產生 data item` 之前，支持測試台未收尾。不支持特定永久洩漏數量。 |
| `session_manager` | `26.0s` 通過 → `89.4s` 失敗 | 舊 log 只證明 `session_attach_paths` 收到 `internal timeout`，未指明是哪個 route。本機新配置的 `post-login-probe` 為 `258.954351ms`，不是舊 Windows 根因的證據。 |
| `console_echo_latency` | `7.5s` 失敗 → `31.5s` 失敗 | 前次是洪流 p99 `26.5611ms`、按鍵案例通過；後次才是按鍵 p99 `87.5721ms`。不是按鍵連紅兩次，不能據此延伸 T9。 |

### 3．略過、排除與判準

沒有新增 `ignore`、skip、binary 排除或凍結鎖變更。引號斷言移除後仍有更直接的同機完整比對。**不能簽認所有測試判準均有效**：本輪有可實跑的假綠，也有靠排程才能命中指定分支的 Windows 測試。

### 定向實跑

`$L` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`；Cargo 使用指定的 `CARGO_TARGET_DIR`。下列依序執行，未跑完整 pytest、Docker、bundle 或原生 Windows。**本輪沒有新增或修改 `.py` 測試檔**；另跑了與覆蓋率及 changelog 相關的兩檔。

| 命令 | 最後結果行 |
|---|---|
| `$L cargo test -p sw-daemon --features test-fakes --test framing -- --show-output` | `test result: ok. 25 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.47s` |
| `$L cargo test -p sw-daemon --features test-fakes --lib framing` | `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 12 filtered out; finished in 0.00s` |
| `$L cargo test -p sw-daemon --features test-fakes --test handoff_stop host_windows_task -- --show-output` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 24 filtered out; finished in 3.70s` |
| `$L cargo test -p sw-core --features test-fakes --test session_manager session_attach_paths -- --show-output` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 153 filtered out; finished in 0.67s` |
| `TMPDIR="$CARGO_TARGET_DIR/tmp/ci\"root" $L cargo test -p sw-daemon --features test-fakes --test file_transfer_rpc session_log_dir_create_error_matches_python_via_rpc` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out; finished in 0.14s` |
| `$L cargo check -p sw-pal -p sw-daemon -p sw-core --features test-fakes --tests --target x86_64-pc-windows-gnu` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 28.57s`` |
| `PYTHONDONTWRITEBYTECODE=1 $L python3 -m pytest -q tests/test_rust_coverage_v053.py tests/test_changelog_fragments.py -p no:cacheprovider` | `223 passed in 1.68s` |
| `CARGO_TARGET_TMPDIR="$CARGO_TARGET_DIR/tmp/review-gate-parent-absent-f6e4bdfb" $L cargo test -p sw-daemon --features test-fakes --test handoff_stop host_windows_task_query_retry_respects_ruling_3 -- --show-output` | **`test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 25 filtered out; finished in 0.70s`**；閘門父目錄在執行前後均不存在。這是 finding 2 的假綠。 |
| `$L cargo test -p sw-core --features test-fakes --test session_manager clears_drain_stall` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 152 filtered out; finished in 9.10s` |

### 本輪新增 finding

**V053-f6e4bdf-1 [Medium] `crates/sw-pal/src/rpc_transport/listener_windows.rs:358–381` — Windows 測試沒有證明 poll 是因「變成可寫」而返回。**  
若 drainer 晚於 100 ms 才獲排程，舊 PAL 只需走 poll 逾時便會回 `WouldBlock`，**未套修正也綠**。反過來，若測試主執行緒被暫停、drainer 先排空，正確 PAL 的快路徑會回 `Ok(4)`，反而紅。同檔 `:329–336` 的舊測試也把所有 `WouldBlock` 當作等了至少 50 ms；新語意下，可寫事件提早到達同樣會回 `WouldBlock`。**修法：**將「第一次 send → 等待 → 返回 framing」做成可控制的測試接點，明確令第一次 send 回 `WouldBlock`、poll 回 `POLLWRNORM`，斷言此次只呼叫一次 send。把 poll 真正逾時的案例獨立驗證，不用 `sleep(50ms)` 猜是哪條路徑。保留真 TCP 整合測試。

**V053-f6e4bdf-2 [Medium] `crates/sw-daemon/tests/support/handoff_cli.rs:1090–1124` — 子行程根本沒有逾時，「先輸出再逾時」仍會通過。**  
指定不存在的 `CARGO_TARGET_TMPDIR`，子行程先 flush 診斷字串，接著 `open(gate_path)` 失敗並退出。`Exited` 的錯誤也含該字串，因此「失敗、一次呼叫、零重試、含字串」全部成立。**實跑整支只花 `0.70s`，短於單一案例應經歷的 `1.5s`，卻是 PASS。** **修法：**建立並驗證每次測試獨有的閘門目錄；在分類前直接解構實際 outcome，要求為 `TimedOut` 且指定管線含預期 bytes，再驗分類及零重試。`Exited`、閘門從未成立及觸及硬上限均須讓該案例失敗。

**V053-f6e4bdf-3 [Medium] `crates/sw-daemon/tests/support/handoff_cli.rs:1172–1192` — 「正常退出、stderr 仍被持有」的新測試以八秒睡眠建立競爭窗口，且未釘住退出分支。**  
若測試執行緒在子行程退出後超過八秒才繼續，後代已關閉 stderr；完整讀到 `Ready` 的正確實作會回成功，使測試假紅。反過來，若探測走到「逾時且管線未確認為空」，該錯誤也含「管線」，末行斷言無法區分。**修法：**讓後代持有 stderr 直到測試端明確釋放，以硬上限只防止殘留；在釋放前斷言真實 outcome 恰為 `PipeReadFailed`、退出碼為 0、stdout 已完整讀到、未完成的是 stderr，再驗只查一次，最後回收後代。

**V053-f6e4bdf-4 [Medium] `crates/sw-core/tests/session_manager.rs:1260–1274` — 加入診斷的同時，也換掉了要診斷的原始 profile。**  
原案例是無 prompt、`timeout_s: 2.0`、route 期限 5 秒；現在只保留 `timeout_s: 0.5`。例如 route 內另有 3.5 秒等待，疊上原本已觀測到的約 2 秒 probe 會得到 `internal timeout`，疊上本輪約 0.26 秒的步驟則可得到預期的 `SESSION_NOT_READY`。兩者最終錯誤斷言看似未改，實際上新 CI 已不再執行原組合。這不是說舊 Windows 一定卡在此步。**修法：**保留 `2.0 / 5s` 組合及新增的步驟標籤；若要消除實時成本，用明確的「probe 已進入等待」事件及可控時鐘推進原期限。`0.5` 可以是額外案例，不能取代唯一可定位舊失敗的輸入。

**REMAINING：**仍缺 `f6e4bdfb` 原生 Windows S3／S4、同 SHA 的 `coverage.yml` 四批與合併全綠，以及 Linux／Windows 聯集的逐 crate 總行數與未覆蓋數。未用舊 artifact、Linux 通過或交叉編譯替代。

## 既有碼待辦（不計入結論）

`docs/rust-coverage-v053.md` 的 100% 說明仍待與擁有者的 95% 工作線同步。本輪沒有修改該文件。

## 對裁決的異議（不計入結論）

無。

結論：需修正