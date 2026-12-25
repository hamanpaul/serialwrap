> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-704e7b6-1 | High | 已修 `5e0a8b8d` | 0 | `io_worker` 的 `< 50 ms` 斷言未動。 |
| V053-704e7b6-2 | Medium | 依裁決不處理 | 0 | 同 SHA 的 Windows 四批結果及跨平台聯集由編排者取得；不計入本段，也不宣稱已量到。 |
| V053-704e7b6-3 | Medium | 已修 `755e03a8` | 0 | Windows 的 `rust-2-dev` 與 `state_schema` 前置未動。 |
| V053-704e7b6-4 | Medium | 已修 `5e0a8b8d` | 0 | 同機 Python、`-X utf8` 與位元組輸出的比對未動。 |
| V053-704e7b6-5 | Medium | 已修 `5e0a8b8d` | 0 | WAL 索引失效及 detach 斷言未動。 |
| V053-704e7b6-6 | Medium | 已修 `5e0a8b8d` | 0 | alias 衝突回滾斷言未動。 |
| V053-704e7b6-7 | Medium | 已修 `5e0a8b8d` | 0 | INFO 捨棄、WARNING 保留的斷言未動。 |
| V053-704e7b6-8 | Medium | 已修 `5e0a8b8d` | 0 | 預設 `warn` 寫入 file sink 的斷言未動。 |
| V053-704e7b6-9 | Low | 已修 `bccc0d1f` | 0 | 純逾時仍須確認兩條管線均已讀至 EOF 且為空，才可重試。 |
| V053-704e7b6-10 | Low | 已修 `7afe8263` | 0 | 假裝置讀空、逾時報錯及 join 的處理未動。 |
| V053-704e7b6-11 | Low | 已修 `e4151c99` | 0 | 插樁、相依最佳化與 Windows 分批設定未動。 |
| V053-704e7b6-12 | Low | 已修 `7a12d780` | 0 | `runner.py:603` 只將 `None` 視為未指定；`""` 與全空白均回 2，且不建立輸出目錄。 |
| V053-3391ac5-1 | Medium | 已修 `4a8128f4` | 0 | 正式建置仍採用 `build_invocation` 的命令與環境。 |
| V053-3391ac5-2 | Low | 已修 `4a8128f4` | 0 | `v053_convergence` 預設 900 秒未動。 |
| V053-3391ac5-3 | Low | 已修 `4a8128f4` | 0 | wrapper 插樁旗標來源未動。 |
| V053-3391ac5-4 | Low | 已修 `7afe8263` | 0 | 固定 golden 與主機相關路徑的比對仍分開，沒有新增略過。 |
| V053-3391ac5-5 | Low | 已修 `4a8128f4` | 0 | Windows `py/python.exe` 僅供雜湊核對的限制未動。 |
| **V053-e4151c9-1** | **Medium** | **未修** | **3** | `15b35f63` 已改用同一個 READY 測試台及正式 TX 取樣；但 `console_echo_latency.rs:235–239` 在 `push_input` **之前**丟棄整塊資料，`:644` 更要求 `enqueued_bytes == 0`。仍沒有測到前輪指定的「已入列但未送抵 UART」。 |
| V053-e4151c9-2 | Medium | 已修 `bccc0d1f` | 0 | runner 的 `--show-output` 接線未動。 |
| V053-e4151c9-3 | Medium | 已修 `bccc0d1f` | 0 | 真逾時仍依兩條管線的讀取結果分類，不從 `TIMEOUT` 字串猜測。 |
| V053-e4151c9-4 | Medium | 已修 `bccc0d1f` | 0 | 含 `O'Brien` 的路徑仍與同機 Python 完整比對。 |
| V053-e4151c9-5 | High | 已修 `bccc0d1f` | 0 | 預設 900 秒、顯式 4000 秒的案例未動；所在 Python 測試檔已實跑。 |
| V053-e4151c9-6 | Medium | 已修 `bccc0d1f` | 0 | 滿載後再觀察兩輪 hub，並精確驗證 `data`、`pending` 的斷言保留。 |
| V053-04c1eff-1 | Medium | 依裁決不處理 | 0 | 接受 2 秒後最多再等一次 100 ms 輪詢才關線；`57dcead4` 已同步 framing、PAL 文件註解與 changelog，沒有放寬測試容差。 |
| V053-04c1eff-2 | Medium | 已修 `9afab8ea` | 0 | S1、S4 的真連線背壓交握、EOF／重設、完整長度與後續 ping 斷言未動。 |
| V053-04c1eff-3 | High | 已修 `f6e4bdfb` | 0 | 正常退出後，兩條管線都完整才得到 `Exited`；其餘仍為 `PipeReadFailed` 且不重試。 |
| V053-04c1eff-4 | Medium | 已修 `f6e4bdfb` | 0 | 路徑錯誤的完整 Python oracle 未動。 |
| V053-04c1eff-5 | Medium | 已修 `f6e4bdfb` | 0 | 5 秒 route 期限及步驟標籤保留；這不等於舊 Windows 停滯已定位。 |
| V053-04c1eff-6 | Medium | 已修 `f6e4bdfb` | 0 | 逾時從 flush 後的閘門成立才起算；閘門失敗仍能綠的問題也已另修如下。 |
| V053-f6e4bdf-1 | Medium | 已修 `57dcead4` | 0 | 正式 Windows `Write::write` 使用可注入接點；可寫與逾時分開測，均要求一次 send、一次 wait。舊 50 ms 下界已移除，真 TCP 案例保留。 |
| V053-f6e4bdf-2 | Medium | 已修 `da280596` | 0 | 建立專屬目錄；分類前要求實際為 `TimedOut`、指定管線含預期輸出且閘門存在。開檔失敗而得到 `Exited` 不再能綠。 |
| V053-f6e4bdf-3 | Medium | 已修 `da280596` | 0 | 後代持有 stderr；釋放前驗 `PipeReadFailed`、rc 0、stdout 已讀 5 bytes、stderr 未到 EOF；釋放後等 `done`。 |
| V053-f6e4bdf-4 | Medium | 已修 `ccc5f7fa` | 0 | 已還原 `timeout_s: 2.0`／5 秒 route 原組合，移除 0.5 秒替代值。實跑七個步驟均有起訖，`post-login-probe` 為 `2.059084513s`。 |

## B 新發現

1. **逐項裁決：**兩項由裁決排除或接受；空 shard、Windows 寫入接點、兩項子行程交握、原 attach profile 均已落實。剩下兩個不同的情境：洪流負對照仍未製造「入列後遺失」（A）；按鍵 T9 的控制要求沒有與按鍵處理重疊（下列新 finding）。
2. **略過與門檻：**未新增 `ignore`、skip、binary 排除，未動凍結鎖、覆蓋率分母或一般 CI 門檻。按鍵一般模式仍嚴格要求 `p99 < 10 ms`，等於 10 ms 會失敗；洪流的一般門檻仍為 20 ms。問題不是採用了獲准的 T9 例外，而是新測試在什麼時候送出控制要求。

審查者：`gpt-6.2-astra`（pi API）。已讀 `brief-a4-fin.md`，執行 `git log --stat f6e4bdfb..8ce7fe4e` 並逐一 `git show` 六個 commit；無 merge。審查前後均為乾淨的 detached `8ce7fe4e`。

**V053-8ce7fe4-1 [Medium] `crates/sw-core/tests/console_echo_latency.rs:488–502` — 插樁模式只在按鍵已回顯、且再等 5 ms 後才送 `GetState`。**  
`echo_sample` 要等 UART 已收到按鍵、console 也已收到回顯才返回。此後測試才送控制要求，而且等它回來才送下一鍵。因此，即使產品在單鍵 UART 寫入在途時遺失 `GetState`、寫入結束後又可正常回覆，這支測試仍會得到 **500 個樣本、10/10 READY、PASS**。實跑的 10/10 證明了按鍵之間可以查狀態，不能證明按鍵處理中控制要求沒有被卡住。  
**修法：**只在插樁模式，用假 UART 的寫入同步點扣住一個已開始的按鍵寫入；此時送 `GetState`，要求在放行寫入前收到 `READY`，再放行並驗證該鍵的回顯。以事件證明兩者重疊，安全上限只防止測試掛死。保留 500 筆樣本、實測毫秒輸出與一般 CI 的 10 ms 門檻。

**A 中未修項的判別依據。** `V053-e4151c9-1` 不重編為新 finding。實作者的「算入 READY 累計 TX」突變確實有紅燈；它證明了本輪修到的部分。但若把正式 `flood_tx_bytes` 取樣誤接到 `enqueued_bytes`，正常測試兩者皆非零；本輪負對照兩者皆為零，`:130` 又會因「沒有入列」直接拒絕。這樣即便產品把**已入列**的 `f` 全部遺失，測試也無法區分入列與送達。修法是保留 `push_input`，在入列後、假 UART 記錄送達前只丟棄 `f`，要求同一 rig 上 `enqueued_bytes > 0`、`flood_tx_bytes == 0`，且因未送達而拒絕。不要用手工覆寫觀測值代替。

### 定向實跑

`$L` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。Cargo 使用指定的 `CARGO_TARGET_DIR`，測試依序執行。本輪唯一修改的 Python 測試檔 `tests/test_rust_coverage_v053.py` 已完整實跑，未停用 `conftest.py`。

| 命令 | 最後結果行 |
|---|---|
| `PYTHONDONTWRITEBYTECODE=1 $L python3 -m pytest -q tests/test_rust_coverage_v053.py tests/test_changelog_fragments.py -p no:cacheprovider` | `224 passed in 1.27s` |
| `$L cargo test -p sw-core --features test-fakes --test console_echo_latency -- --show-output` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.88s` |
| `SW_COVERAGE_INSTRUMENTED=1 $L cargo test -p sw-core --features test-fakes --test console_echo_latency -- --show-output` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.03s` |
| `$L cargo test -p sw-pal --lib rpc_transport` | `test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 57 filtered out; finished in 0.00s` |
| `$L cargo test -p sw-daemon --features test-fakes --test handoff_stop host_windows_task -- --show-output` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 24 filtered out; finished in 3.64s` |
| `$L cargo test -p sw-core --features test-fakes --test session_manager session_attach_paths -- --show-output` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 153 filtered out; finished in 3.24s` |
| `$L cargo check -p sw-pal -p sw-daemon -p sw-core --features test-fakes --tests --target x86_64-pc-windows-gnu` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 20.23s`` |
| `python3 -m tools.contracts check` | `ok: True`（取結果 JSON 的 `ok` 欄；退出碼 0） |
| `python3 scripts/rust/check_cfg_boundary.py` | 無輸出，退出碼 0 |
| `python3 -m policy_check --repo .` | `fail: 0`、`warn: 2`，退出碼 0 |

按鍵 p99：一般模式 `1.293 ms`；開啟 T9 判定分支 `1.266 ms`、控制回應 `10/10`。後者是**判定分支實跑**，不是 LLVM 插樁量測。另核對實作者原始測試輸出：空 shard、算入 READY TX、可寫後重送、閘門開檔失敗、後代不持有 stderr 均有對應紅燈。未修改工作樹重做突變；未跑完整 pytest、workspace、Docker、bundle 或原生 Windows。Windows 交叉編譯成功不作為原生執行證據。

## 既有碼待辦（不計入結論）

- 保留的 Windows 真 TCP 測試 `listener_windows.rs:343–382` 仍可能因 drainer 先獲排程而合法走快路徑 `Ok(4)`，造成假紅。這是前輪已有的整合測試時序問題；本輪新增的替身已能獨立證明「可寫後不重送」。
- `docs/rust-coverage-v053.md` 的 100% 說明與擁有者 95% 工作線的同步仍待處理；本輪未改該檔。

## 對裁決的異議（不計入結論）

無。

**REMAINING：**`V053-e4151c9-1` 的入列後丟棄負對照，以及 `V053-8ce7fe4-1` 的按鍵在途控制要求驗證。未發現本輪 Windows 正式寫入路徑引入新的產品行為錯誤。

結論：需修正