> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-0602d2b-1 | Low | 未修 | 1 | `changelog.d/v053-d1-memory.md` 本輪沒有變動；「正式數字待安靜時段重量」仍在，原始資料仍只在 `/tmp`。 |
| V053-0602d2b-2 | Low | 未修 | 1 | `v053_mem_dispatcher.rs` 沒有變動，實時判定仍在。 |
| V053-0602d2b-3 | Low | 未修 | 1 | `v053_mem_command_record.rs` 沒有變動。本輪新增的 `v053_spool_parity.rs:573` 又用了同一寫法（設 `SW_V053_D2_WRITE_GOLDEN` 時寫檔後直接通過）。 |
| V053-0602d2b-4 | Low | 未修 | 1 | `lane.rs` 沒有變動。 |

前輪沒有 High／Medium。

## B 新發現

背景事實：`d2-spool/status.ndjson` 記錄實作回合以 rc=124 逾時結束，brief 的最後一步（量測表、`changelog.d/v053-d2-spool.md`、回報）沒有進 commit。

### 審查清單逐點結果

**1. P2：在記憶體與落地兩條路徑上，我沒有找到讓回應不同的輸入或時序；但落地目錄本身讓 3 支既有黑箱測試轉紅（V053-aba4d8d-1）。**
- golden 由 e49a385c 提交，當時 `crates/sw-core/src` 與 0602d2b8 無差異，之後沒再改過。
- 落地模式（每步寫完、並行、慢寫入、卡住、建檔失敗、寫到一半失敗）都逐行比對同一份 golden。
- 索引只在同一個 `Arc<str>` 仍在原位時才換成檔案位置；讀取先在鎖內取參考、鎖外讀檔，淘汰與讀取交錯時檔案不會先被刪。
- `command.get` 的 `stdout` 鍵位置不變；內部呼叫端改用 `get_meta`，都只讀狀態欄。

**2. P3、P4：沒有發現漏資料、卡住、空內容當成功或無上限成長。**
- 寫入失敗後該份 capture 留記憶體，已寫出的段仍可讀；讀取失敗在 `command.get` 與 `command.result_tail` 都轉成 `EXCEPTION`。
- 慢磁碟時 Flush 工作每份 capture 最多一個，Output 工作超過 1024 會清掉已淘汰者，Delete 工作數不超過實際檔案數。
- 讀檔在 session actor 執行緒上做，列為 Low（-6）。

**3. P5：刪檔條件夠嚴；殘留在下一次同版啟動時會清。**
- POSIX 以目錄 fd 為基準，`O_NOFOLLOW`，只刪名稱完全符合、本人擁有的一般檔案；沒搶到目錄鎖的一方不列目錄、不刪檔。
- 不會被清的情況：下一次啟動的是 0.5.2 或 Python（回滾）、改用別的 state 目錄、刪除失敗。前兩者文件沒寫。
- `shutdown()` 不釋放目錄鎖，列為 Low（-10）。

**4. P7：內容不比 WAL 多；但 `wal reset` 與 `session clear` 之後檔案仍在，與 brief P5 的字面不符。**
- 落地內容只有 capture 的段與 `stdout`，來源是已遮蔽的 RX；登入與 human 密碼輸入兩種情況有測試。
- `wal reset` 只輪替 WAL、不刪資料，修正前這兩個時點也不清 capture。實作者為守住 P2 而不刪，並寫進規格與 README；這需要編排者裁決（-5）。
- brief 寫的「console 解鎖期間」沒有 `console_unlock_env` 的測試（-9）。

### 實際執行的命令與最後一行

cargo 與 pytest 都經 `light-slot`。本次 diff 沒有新增或修改 Python 測試檔；下表的 pytest 是為了查證 -1 而跑的既有檔。

| 命令 | 最後一行 |
|---|---|
| `cargo test -p sw-core --features test-fakes --test v053_spool --test v053_spool_parity --test v053_spool_mem` | `test result: ok. 9 passed; 0 failed; … finished in 20.25s`（另兩個為 23 passed、1 passed） |
| `cargo test -p sw-daemon --features test-fakes --test v053_spool_rpc` | `test result: ok. 2 passed; 0 failed; … finished in 20.31s` |
| `cargo test -p sw-pal --features test-fakes --test spool_fs` | `test result: ok. 10 passed; 0 failed` |
| `cargo test -p sw-core --features test-fakes --test arbiter --test capture_p7 --test v053_mem_command_record` | `test result: ok. 2 passed; 0 failed`（另兩個為 38、15 passed） |
| 同上 `--test v053_spool -- p8_failed_deletes p1_freed p4_slow`，連跑 40 次 | 40 次皆 `test result: ok. 4 passed; 0 failed` |
| `cargo test -p sw-daemon --features test-fakes --test daemon_log --test daemon_process -- unwritable_state_dir` | 兩個皆 `test result: ok. 1 passed; 0 failed` |
| `cargo check -p sw-pal -p sw-core -p sw-daemon --target x86_64-pc-windows-gnu` | `Finished dev profile` |
| `cargo check -p sw-core -p sw-daemon -p sw-cli` | `Finished dev profile` |
| `python3 -m tools.contracts check`；`python3 scripts/rust/check_cfg_boundary.py` | `"findings":[],"ok":true`；rc=0 |
| `SERIALWRAP_CLI_EXE=<target>/debug/serialwrap SERIALWRAP_DAEMON_EXE=<target>/debug/serialwrapd SERIALWRAP_AB_LABEL=rust-linux python3 -m pytest -q tests/contract_blackbox/slice21/test_state_file_compat.py -k "non_dict or lone_surrogate_in_unknown or harness_smoke" -p no:cacheprovider --basetemp=<快取目錄>` | `3 failed, 1 passed, 6 deselected in 1.22s` |

未實跑：sw-core／sw-daemon 整包、`policy_check`、release 建置、量測台、原生 Windows。

### Finding

- **V053-aba4d8d-1 [Medium]** `crates/sw-daemon/src/daemon_main.rs:1558-1572`、`tests/contract_blackbox/slice21/test_state_file_compat.py:25,75,164` — Rust daemon 啟動後 state 目錄多出 `spool/`，3 支既有黑箱測試轉紅。
  - 失敗的是 `test_non_dict_json_not_backed_up` 與 `test_lone_surrogate_in_unknown_key_starts_normally` 的兩個參數。
  - 預期 `_state_files(d) == ["state.json"]`，實際 `['spool', 'state.json']`（上表最後一列實測）。
  - `.github/workflows/rust.yml:227` 的 rust-blackbox job 會跑這個檔。brief 禁止實作者跑 `tests/contract_blackbox/`，所以沒被發現。
  - 我沒有在 0602d2b8 上對照實跑；多出的項目只有 `spool`，而它由本輪新增的 `Spool::open` 建立。
  - 修法：`_state_files` 比照 `serialwrapd.log` 排除 `spool` 目錄，「沒有備份與暫存檔」的斷言不變。這是黑箱測試的修改，需獨立審閱，PR 描述寫明理由。延後建立目錄不夠，跑過大輸出之後目錄仍會出現。

- **V053-aba4d8d-2 [Medium]** `crates/sw-pal/src/spool.rs`（整檔）、`crates/sw-pal/src/spool_fs/posix.rs` — daemon 體積守門未過。
  - brief 規定 daemon 體積增加不得超過 25 KB。
  - 我對實作者量測用的執行檔（`/tmp/sw.aRyH7u/bins/{base,cand}/serialwrapd`，cand 於 02:01 建置）做 `strip`：base 6,066,664、cand 6,103,664，增加 37,000 bytes。c8d718d1 的 commit 訊息也寫「約 37,000 bytes」。
  - 我沒有自己重建 release；cand 對應哪個 commit 只能由建置時間推定為 4c47bd59 前後（aba4d8db 之後只改文件）。請編排者以正式的體積檢查確認。
  - 修法：再縮到 25 KB 以內，或由編排者裁決放寬並寫進 `rulings/v053.md`。可縮的方向：未掛 `test-fakes` 的測試專用方法與 `fail_next_spawn` 分支（見 -8）、WARNING 字串、`read()` 的合併讀取。不得不提就合併。

- **V053-aba4d8d-3 [Medium]** `crates/sw-pal/src/spool.rs:36`、`crates/sw-core/tests/v053_spool_mem.rs:7`、`crates/sw-core/tests/v053_spool_parity.rs:643` — 三處寫「見 changelog」，但 `changelog.d/v053-d2-spool.md` 不存在，量測結果無法追溯到 commit。
  - P6 門檻 1024 的量測依據、SPEC-GAP 說明、量測表、原始資料路徑、BC 建議內容都沒有進 repo。
  - 既有原始資料 `d2-spool/measure/d2-mem-final.jsonl` 顯示，5 份滿載 capture 的匿名記憶體為 7,084～7,104 KB，目標是 ≤2,970 KB，未達；目前沒有任何地方寫明。
  - 512 筆 4 KB 輸出：0.5.2 約 10,232 KB、本版 3,568～3,804 KB，對 0.5.2 少一半以上；對 0602d2b8（約 6,100～6,360 KB）沒有少一半。
  - 大輸出命令 CPU 與全速 RX CPU 的守門沒有資料（`bench-rx/` 是空的）。
  - 量測用的執行檔只在 `/tmp/sw.aRyH7u/`，重開機就消失。
  - 修法：先把 `/tmp/sw.aRyH7u/bins` 複製到 b-log。補 `changelog.d/v053-d2-spool.md`，逐列寫目標、實測、是否達標，未達的照實寫。補量兩項 CPU 守門。回報列出建議的 BC 內容：落地檔、讀取失敗回 `EXCEPTION`、新增的 WARNING。

- **V053-aba4d8d-4 [Low]** `crates/sw-pal/src/spool.rs:377-386,623` — 測試用的 `wait_idle` 在重試刪檔期間會誤報靜止。
  - 寫入執行緒先把 `busy` 設為 false、取走 `retry_deletes`、放鎖，才去刪檔；這段期間三個條件都成立。
  - `p8_failed_deletes_are_retried_then_swept` 之後斷言「檔案已刪」與「已記 WARNING」，可能在刪檔完成前就檢查。我連跑 40 次沒有重現，窗口只有一次 unlink 的時間。
  - 修法：取走 `retry_deletes` 前設 `q.busy = true`，處理完再清。

- **V053-aba4d8d-5 [Low]** `docs/serialwrap-spec.md:770`、`README.md:440` — `wal reset` 與 `session clear` 不刪落地檔，與 brief P5 字面不符，需編排者裁決。
  - 照字面刪檔會讓 `command.result_tail` 讀不到，違反 P2；兩者要同時成立，只能在這兩個時點把內容讀回記憶體再刪檔。
  - 我沒有找到實害情境：`wal reset` 是輪替，資料本來就還在磁碟。
  - 修法：由編排者裁決維持現狀，或改為讀回記憶體後刪檔；結果寫進 `rulings/v053.md` 與 fragment。

- **V053-aba4d8d-6 [Low]** `crates/sw-core/src/session_core.rs:12556`、`crates/sw-pal/src/spool.rs:844` — `result_tail` 的讀檔在 session actor 執行緒上做，讀取慢時該 session 的事件處理跟著停。
  - 讀取久到超過 route 逾時時，service 會改回 fallback：running 的命令得到 `ok:true` 加空 `chunks`（cursor 不前進），done 的命令得到 `CMD_NOT_FOUND`。
  - WAL 寫入本來就在 reader 執行緒上同步做，慢磁碟的暴露面沒有因此變大，所以列 Low。
  - 修法：actor 只回索引快照，由 RPC handler 執行緒讀檔；或在文件寫明。

- **V053-aba4d8d-7 [Low]** `crates/sw-core/src/session_core/console.rs:642` — 只看 `error_code` 卻仍用 `registry.get()`，會在 actor 上讀落地的 `stdout`，讀失敗還多記一筆 WARNING。
  - 修法：改用 `get_meta()`。

- **V053-aba4d8d-8 [Low]** `crates/sw-pal/src/spool.rs:333,623-665` 與 `ChunkStore::residency`、`OutputBlob::file_name`、`CommandRegistry::stdout_spool_state` — 測試專用的方法與 `fail_next_spawn` 分支沒有掛 `test-fakes`；`queued_jobs` 沒有任何呼叫端。
  - 覆蓋率 K6 要求沒有引用的產品函式刪除。
  - 修法：以 `#[cfg(feature = "test-fakes")]` 包住，刪掉 `queued_jobs`。

- **V053-aba4d8d-9 [Low]** `crates/sw-core/tests/v053_spool.rs:284,452-454,461,491,502,507` — 以實時作判定，屬「測試的決定性」第 1 點與 T8 要逐支裁決的類型。
  - `appends <= 1` 這類計數也隱含「迴圈在 1 秒內跑完」。
  - 修法：改用 `FaultPlan` 的閘門卡住寫入，再斷言加入與讀取都已完成；實時只留作安全網。
  - 另：brief P7 的「console 解鎖期間」目前由 human 在 `Password:` 輸入密碼的測試代替，請補一支 `console_unlock_env` 的版本。

- **V053-aba4d8d-10 [Low]** `crates/sw-pal/src/spool.rs:278-302` — `shutdown()` 清完檔案後不釋放目錄鎖，鎖要到行程結束才放。
  - 舊 daemon 釋放實例鎖後、行程結束前，新 daemon 若已走到開啟落地目錄，會拿到「已由另一個 daemon 使用」而整個生命週期都留記憶體。
  - 窗口很窄，只在舊行程結束得慢（例如結束前等記錄檔寫完）時才碰得到；沒有實測重現。
  - 修法：`shutdown()` 清完後釋放目錄鎖。
  - 文件另補一句：被強制終止後若回滾到 0.5.2 或 Python，殘留檔不會被清。

## 既有碼待辦（不計入結論）

- `crates/sw-daemon/src/service.rs:840-842`：個別 session 的 route 逾時被當成「查無」而繼續走 fallback，是既有設計（審查 F98）；與 -6 併看。
- `crates/sw-core/src/uart_bridge.rs` 的既有警告（`append_with_clock` 等未使用方法）仍在。

## 對裁決的異議（不計入結論）

- brief P1 把落地目錄固定在 state 目錄下，但 WAL 可由 `SERIALWRAP_WAL_DIR` 指到別的磁碟。
  - 失敗情境：使用者為了不讓 UART 內容落在主磁碟，把 `SERIALWRAP_WAL_DIR` 設到加密磁碟或 `/dev/shm`。修正前主磁碟的 state 目錄只有 `state.json`；修正後 capture 與大輸出會寫進 `<state_dir>/spool/`，被強制終止時還會留到下次啟動。
  - 這與 P7「不得出現修正前不會寫進磁碟的內容」在分磁碟的設定下衝突。
  - 建議擇一：落地目錄跟著 WAL 目錄、提供一個關閉落地的設定、或在規格寫明這個限制。

結論：需修正