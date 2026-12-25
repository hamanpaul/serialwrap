> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-704e7b6-1 | High | 已修 `5e0a8b8d` | 0 | `crates/sw-core/tests/io_worker.rs:281` 仍斷言 `< 50 ms`。 |
| V053-704e7b6-2 | Medium | **未修** | **3** | 原項是「Windows 四批與合併量測完成」，不只是修 `framing`。以完整 HEAD SHA 查詢 `coverage.yml`，結果為 `[]`；尚無 `04c1effd` 的兩平台逐 crate 聯集數字。 |
| V053-704e7b6-3 | Medium | 已修 `755e03a8` | 0 | `rust-2-dev` 與 `state_schema` 前置接線不在本輪 diff。 |
| V053-704e7b6-4 | Medium | 已修 `5e0a8b8d` | 0 | 重寫後的 Python oracle 仍用同機 Python、`-X utf8` 與明確的 UTF-8 位元組輸出。 |
| V053-704e7b6-5 | Medium | 已修 `5e0a8b8d` | 0 | WAL 索引失效及 detach 斷言未動。 |
| V053-704e7b6-6 | Medium | 已修 `5e0a8b8d` | 0 | alias 衝突回滾的結果斷言保留。下方 B-5 是本輪改動 RPC 期限的另一問題。 |
| V053-704e7b6-7 | Medium | 已修 `5e0a8b8d` | 0 | INFO 捨棄、WARNING 保留的斷言未動。 |
| V053-704e7b6-8 | Medium | 已修 `5e0a8b8d` | 0 | 預設 `warn` 寫入 file sink 的斷言未動。 |
| V053-704e7b6-9 | Low | 已修 `bccc0d1f` | 0 | 與實作者自評不同：這項隨 e4151c9-3 一起修到。逾時分支必須確認兩條管線均已讀至 EOF 且皆為空，才重試。 |
| V053-704e7b6-10 | Low | 已修 `7afe8263` | 0 | 假裝置讀空、逾時報錯與 join 的修正保留。 |
| V053-704e7b6-11 | Low | 已修 `e4151c99` | 0 | 工作區插樁、外部相依最佳化、Windows 前置與分批說明保留。 |
| V053-704e7b6-12 | Low | **未修** | **3** | `scripts/rust/coverage_v053/runner.py:603` 仍以真假值判斷，明確傳入 `--shard ''` 仍被當作未指定。列 Low backlog，不單獨擋放行。 |
| V053-3391ac5-1 | Medium | 已修 `4a8128f4` | 0 | 實際建置仍使用 `build_invocation` 回傳的命令與環境，本輪未改該路徑。 |
| V053-3391ac5-2 | Low | 已修 `4a8128f4` | 0 | `v053_convergence` 預設仍為 900 秒，未重新列為重型 binary。 |
| V053-3391ac5-3 | Low | 已修 `4a8128f4` | 0 | wrapper 旗標仍由 `rustflags(platform)` 產生。 |
| V053-3391ac5-4 | Low | 已修 `7afe8263` | 0 | 固定 golden 現已獨立驗證，不再因當地語系或暫存路徑不同而略過。 |
| V053-3391ac5-5 | Low | 已修 `4a8128f4` | 0 | Windows `py/python.exe` 僅供雜湊核對的限制保留。 |
| V053-e4151c9-1 | Medium | **未修** | **1** | **正式計數已修，指定的負對照未完成。** `console_echo_latency.rs:208、276–277` 已從 READY 後的位移計算實際 `f`。但 `:533–542` 是另建一個從未灌洪流的 rig，再把算出的零填入原觀測值。若只把正式取樣改回累計 `tx_len()`，這支負對照仍會綠。應在**同一個**已 READY、確有 enqueue 的 rig 只丟棄 `f`，讓正式取樣及判定自行轉紅。 |
| V053-e4151c9-2 | Medium | 已修 `bccc0d1f` | 0 | `run_binary` 對該 binary 實際傳 `--show-output`；本機成功案例的 libtest 輸出確有 p50、p95、p99、max。尚未把它當成 HEAD 的 Windows CI 產物。 |
| V053-e4151c9-3 | Medium | 已修 `bccc0d1f` | 0 | 不再從合成的 `TIMEOUT` 猜測有無輸出。真實子行程先寫 stdout／stderr 再逾時的測試已跑過；B-3 是新引入的**正常退出**分支問題。 |
| V053-e4151c9-4 | Medium | 已修 `bccc0d1f` | 0 | 原本 Windows `O'Brien` 路徑不再被固定 golden 後綴拒絕；產品錯誤現在與同機 Python 完整比對。新加的額外斷言在另一種合法路徑會假紅，已獨立重現，見 B-4。 |
| V053-e4151c9-5 | High | 已修 `bccc0d1f` | 0 | `tests/test_rust_coverage_v053.py:1308–1309` 同時保留 `900 → 900` 與顯式 `4000 → 4000`；整檔實跑通過。 |
| V053-e4151c9-6 | Medium | 已修 `bccc0d1f` | 0 | 現在必須達上限、再觀測至少兩輪 hub，且最終 `data`、`pending` 必須恰等於上限。未完成交握不能靠部分快照通過。 |

## B 新發現

審查者：`gpt-6.2-astra`（pi API）。已逐一核對 `bccc0d1f`、`ddb7532c`、`2ffcf89a`、`04c1effd`；區間內沒有 merge commit。

### 1．S1～S4：哪些有先紅證據，哪些只有防回歸

| 情況 | 核對結果 |
|---|---|
| S1：每 50 ms 讀 512 KiB | **有先紅證據。** 原始執行紀錄中，舊 `framing` 耗時 `4.412207145s`，讀完 `50,331,677` bytes；本輪 HEAD 的同一案例通過。單元測試另驗證進入時已過期為零次寫入、第一塊後到期不再寫下一塊。 |
| S1：完全不讀／正常讀 | Linux 舊碼本來就通過，不能算先紅。正常讀案例保留完整內容與長度斷言；完全不讀案例未證明停止時確實已有寫入受阻，見 B-2。 |
| S2：停止中的正常回應 | `StopOnFirstWriteStream` 在寫出前 4 bytes 後觸發停止，再逐字比對完整 `daemon.stop` 回應。這能擋住「看到停止旗標立即截斷」，是有效的防回歸；不是移除本輪改動就會紅的證據。本機真 TCP 的兩筆並行回應也通過。 |
| S3：Windows 阻塞傳送 | 正式 `accept` 已接上非阻塞 `WinRpcServerStream`，不是只在測試建立 wrapper。Windows GNU target 含測試編譯通過；舊版原生 Windows 有 trickle-reader 紅燈，**HEAD 沒有原生綠燈**。另有輪詢醒來後越過總期限仍再寫一次的路徑，見 B-1。 |
| S4：未停止的慢讀與吞吐 | 本機 48 MiB 完整送達，耗時 `574.112714ms`。前半段雖然延遲讀取 2.4 秒，卻未證明送端被阻塞 2 秒，不能據此排除舊 Windows 行為，見 B-2。單次 Linux 耗時也不是 Windows 吞吐對照。 |

未發現新的正常回應必然遭截斷，亦沒有證據顯示新 Windows 路徑會像舊版一樣卡滿五秒；但這兩點都不能取代 S1 精確期限及原生 Windows 驗收。

### 2．五支 Windows 紅燈的歸因

核對 `chain-cov/a4-win2/{51724412772,51765090270}/` 的 `meta.json`、`run.tsv` 與原始 binary log。兩次 Windows artifact 的 commit 分別為 `3391ac5a`、`e4151c99`。

| Binary | 前次 → 後次 | 證據支持到哪裡 |
|---|---|---|
| `sw_proto` | `1482.2s` 通過 → `2401.1s` 逾時 | 窮舉測試確有長尾；四個改寫迴圈仍驗證全部輸入，scoped thread 的 panic 會使測試失敗。原始本機對照 `58.15s → 37.99s` 可追溯；Windows 此次為何慢到 2400 秒、平行化後能否過，仍未證明。 |
| `command_exec` | `105.8s` 通過 → `902.5s` 逾時 | log 有多支逾 60 秒，包括 `bc22_echo_trim_before_at_after_tx_boundary`；該案例本機 `0.18s` 通過。沒有 Windows 執行緒或等待事件證據足以定為主機停滯。 |
| `drain_release_e2e` | `34.4s` 通過 → `217.0s` 失敗 | 歸因有直接支持：20 輪 release 完成；其後 cancel 第 0～13 輪逐輪印出 `ActorRig 收尾逾時`，最後才報 `flood 未產生 data item`。本機加顯式 Shutdown 後三組各 20 輪通過。log 證明未按時收尾，未量到「永久洩漏 70 條」這個數字。 |
| `session_manager` | `26.0s` 通過 → `89.4s` 失敗 | 證明的是 `session_attach_paths` 收到 `internal timeout`。該案例有多個 route 呼叫，panic 在共用解包函式；log 沒指出哪次 route、為何等不到回覆。不能由放大 RPC timeout 後本機綠燈反推根因，見 B-5。 |
| `console_echo_latency` | `7.5s` 失敗 → `31.5s` 失敗 | **同 binary，不同失敗案例。** 前次紅的是洪流控制 p99 `26.5611ms`，按鍵回顯明列 `ok`；後次洪流案例通過，紅的是按鍵回顯 p99 `87.5721ms`。實作者所稱「按鍵連兩次超過 10 ms」與原始 log 不符，不能作為延伸 T9 的依據。 |

### 3．略過、排除與門檻

沒有新增 ignore、skip、binary 排除或凍結鎖變更。按鍵回顯 `< 10 ms`、一般洪流模式的 20 ms 門檻，以及 OD-45 的 data-item 數量斷言都保留。**不能簽認「沒有改寬判準」**：B-3 會採信未完整取得的探測結果；B-5 改的是交給受測 RPC 的 timeout，不全是測試外層安全網。

### 定向實跑

下列 `$L` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`；Cargo 均使用指定的 `CARGO_TARGET_DIR`。測試依序執行，未跑完整 pytest、Docker 或 bundle。

| 命令 | 最終結果 |
|---|---|
| `PYTHONDONTWRITEBYTECODE=1 $L python3 -m pytest -q tests/test_rust_coverage_v053.py -p no:cacheprovider` | **`222 passed in 1.20s`**。這是本輪唯一修改的 Python 測試檔。 |
| `$L cargo test -p sw-daemon --features test-fakes --lib --test framing framing` | lib：`3 passed; 0 failed`；最後一個 binary：`1 passed; 0 failed; 0 ignored; 0 measured; 24 filtered out; finished in 0.00s`。另以次列跑完整 framing 檔。 |
| `$L cargo test -p sw-daemon --features test-fakes --test framing -- --show-output` | `25 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.13s` |
| `$L cargo check -p sw-pal -p sw-daemon --tests --features test-fakes --target x86_64-pc-windows-gnu` | `Finished dev profile [unoptimized + debuginfo] target(s) in 12.34s`；僅為交叉編譯。 |
| `SW_COVERAGE_INSTRUMENTED=1 $L cargo test -p sw-core --features test-fakes --test console_echo_latency -- --show-output` | `4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.93s` |
| `$L cargo test -p sw-core --features test-fakes --test drain_release_e2e release_handled_within_one_data_item_under_flood -- --show-output` | `1 passed; 0 failed; 0 ignored; 0 measured; 14 filtered out; finished in 1.51s` |
| `$L cargo test -p sw-core --features test-fakes --test session_manager session_attach_paths` | `1 passed; 0 failed; 0 ignored; 0 measured; 153 filtered out; finished in 3.26s` |
| `$L cargo test -p sw-core --features test-fakes --test command_exec bc22_echo_trim_before_at_after_tx_boundary` | `1 passed; 0 failed; 0 ignored; 0 measured; 563 filtered out; finished in 0.18s` |
| `RUST_TEST_THREADS=4 $L cargo test -p sw-proto --lib unicode_name_tests` | `11 passed; 0 failed; 0 ignored; 0 measured; 83 filtered out; finished in 21.96s` |
| `$L cargo test -p sw-daemon --features test-fakes --test handoff_stop host_windows_task_query_retry_respects_ruling_3` | `1 passed; 0 failed; 0 ignored; 0 measured; 24 filtered out; finished in 3.66s` |
| `$L cargo test -p sw-daemon --features test-fakes --test file_transfer_rpc session_log_dir_create_error_matches_python_via_rpc` | 一般暫存路徑：`1 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out; finished in 0.14s` |
| `TMPDIR="$CARGO_TARGET_DIR/tmp/ci\"root"` 加上列相同命令 | **`0 passed; 1 failed; 0 ignored; 0 measured; 6 filtered out; finished in 0.42s`**；rc 101，紅在 `file_transfer_rpc.rs:312`。 |

T9 成功輸出實際為 `p50=210.618µs`、`p95=382.931µs`、`p99=max=455.393µs`，`responded=100/100`、`timed_out=0`；READY 前置 TX 為 24 bytes，洪流 TX 為 1,040,384 bytes，滿載後 hub 再跑 2 輪。這是 **Linux 模式切換**，不是 Windows 插樁量測。另嘗試以 `strace` 觀測 S4，因本機沒有該程式，追蹤未執行；下方 B-2 的緩衝數字來自獨立 loopback 對照，不是 syscall trace。

### 本輪新增 finding

**V053-04c1eff-1 [Medium] `crates/sw-pal/src/rpc_transport/listener_windows.rs:217–229` — 等待可寫後，沒有回到 framing 重查停止期限。**  
例如停止後第 `1.99s`，最後一塊送出遇到 `WouldBlock`；對端在 `2.04s` 讀走資料。`WSAPoll` 使用自己新算的 100 ms 期限，醒來後第 228 行直接再次 `write`。若剛好送完最後一塊，`framing.rs:201–207` 還會走成功、flush。這不只是關線排程略晚，而是**過了 S1 期限又發起一次傳送**。修法：等待可寫與再次傳送之間回到能檢查 `ConnStop` 的層級，並以剩餘停止預算限制輪詢；補「期限前開始等、期限後才可寫」的測試，斷言第二次 send 未發生。

**V053-04c1eff-2 [Medium] `crates/sw-daemon/tests/framing.rs:743–769、895–912` — S1 完全不讀與 S4 慢讀案例，均未建立「送端已受背壓」的前提。**  
S4 只等 handler 被呼叫，然後讓客戶端 2.4 秒不讀。若 256 KiB 回應和 ping 已全部進核心緩衝，即使還原「卡住兩秒就截斷」的實作，案例仍會綠。本機 loopback 對照在客戶端零次讀取時，已一次輪完並送進 `262192` bytes，沒有遇到 `WouldBlock`。反過來，S1 完全不讀案例只等 handler 開始再睡 200 ms；若 48 MiB 尚在序列化，尚未寫入就碰到停止期限，`drained == 0` 也被接受，且讀取逾時與 EOF 都走 `break`。修法：在真實 accepted stream 第一次遇到背壓時發事件；S1 收到事件才發 stop，明確驗證連線關閉；S4 收到事件後維持停讀超過兩秒，再恢復讀取並驗證完整回應及同連線 ping。

**V053-04c1eff-3 [High] `crates/sw-daemon/tests/support/handoff_cli.rs:562–580、625–640` — 監管探測在正常退出分支把讀管線失敗變成可接受的狀態。**  
具體輸入：查詢退出碼為 0、stdout 是 `Ready`，但 stderr reader 回 I/O error，或有後代仍持有 stderr，未能取得 EOF。第 573 行將失敗換成空 `Vec`，之後分類為 `NotRunning:Ready`；前後兩次都如此，監管保護檢查便可通過。舊路徑會傳出管線讀取錯誤或逾時，而不是把缺失的證據當成功。**逾時分支已修，不應倒退；退出分支也須 fail closed。** 兩條管線都取得 `Ok(Ok(bytes))` 才分類 `Exited`，其餘直接失敗、不重試。以「stdout 合法、stderr 未讀完」驗證恰查一次且結果為失敗。

**V053-04c1eff-4 [Medium] `crates/sw-daemon/tests/file_transfer_rpc.rs:306–314` — 新測試再次硬編碼 Python 的引號選擇。**  
POSIX 暫存根含 `"` 是合法的；再接上測試自己的 `O'Brien` 後，完整路徑同時含兩種引號。Python 此時用單引號包住並跳脫內部單引號。**實跑已確認產品錯誤與同機 Python 的完整比對通過，之後才在第 312 行假紅。** 修法：保留含單引號路徑的 RPC 案例與完整 oracle 比對，移除對絕對路徑外層分隔符的額外斷言；若要單測 Python 選擇雙引號的規則，用不含系統暫存根的固定字串。

**V053-04c1eff-5 [Medium] `crates/sw-core/tests/session_manager.rs:24–25、1168–1171` — 對 `session_attach_paths` 的處置只有放大受測 RPC 的期限。**  
`RPC` 不是單純包住測試的 watchdog。它傳給 `SessionManager::route`，再傳給 actor 決定何時回 `internal timeout`。若同一筆 attach 的回覆停滯 8 秒才到，原本輸入 5 秒會回錯；現在輸入 30 秒便可成功，測試也沒有新增證據指出停在哪一步。T2 允許延長等待靜止的安全網，並不能證明這次 RPC 逾時只是安全網太短；本項 brief 也明訂不得只加大秒數。修法：分開測試台安全網與送入 route 的期限；為每個 attach 子情境加標籤及起訖事件，保留原 RPC 輸入，依實際停滯點建立交握或修正產品。`command_exec` 等通知屏障的修改不因此一概列為同一缺陷。

**V053-04c1eff-6 [Medium] `crates/sw-daemon/tests/support/handoff_cli.rs:1052–1078` — 「先輸出再逾時」的回歸測試未交握子行程已經輸出。**  
1500 ms 從 spawn 後起算，不是從 Python 已 flush 起算。在慢速 Windows runner 上，若 Python 超過 1500 ms 才開始執行腳本，第一次探測就是**真的純逾時無輸出**；正確實作依裁決重試，測試卻因 `sub_calls != 1` 而失敗。修法：在測試探測器能觀察到第一筆 stdout／stderr 的位置建立交握，再觸發可控期限；另保留獨立的靜默子行程案例。不以加長 1500 ms 代替交握。

**REMAINING：**尚缺 `04c1effd` 的原生 Windows S3／S4 證據、同 SHA 的 Windows 四批與合併全綠，以及第一份逐 crate 的 Linux／Windows 聯集總行數與未覆蓋數。未用舊 run、交叉編譯或 Linux 綠燈替代。審查前後工作樹皆乾淨。

## 既有碼待辦（不計入結論）

`docs/rust-coverage-v053.md` 的 100% 判定說明仍待與擁有者的 95% 工作線同步。`command_exec` 的 Windows 停滯也仍需原生證據；不把它另算成本輪引入的產品缺陷。

## 對裁決的異議（不計入結論）

無。

結論：需修正