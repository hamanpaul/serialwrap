> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-0602d2b-1 | Low | 未修 | 2 | `changelog.d/v053-d1-memory.md:17` 仍寫「正式數字待安靜時段重量」，本輪沒有動這個檔。 |
| V053-0602d2b-2 | Low | 未修 | 2 | `v053_mem_dispatcher.rs` 沒有變動。 |
| V053-0602d2b-3 | Low | 未修 | 2 | `v053_mem_command_record.rs` 沒有變動；`v053_spool_parity.rs:573` 的同一寫法也還在。 |
| V053-0602d2b-4 | Low | 未修 | 2 | `lane.rs` 沒有變動。 |
| V053-aba4d8d-1 | Medium | 已修 4647c764 | 0 | `_state_files` 只排除名為 `spool` 的真正目錄，其餘斷言不變。以 HEAD 重建的 debug 執行檔實跑整檔，10 passed（前輪同檔 3 failed）。 |
| V053-aba4d8d-2 | Medium | 依裁決不處理 | — | 編排者裁決接受 +37,000 bytes。`bins/base` 與 `bins/cand` 的 `serialwrapd` 為 6,066,664 與 6,103,664 bytes，與紀錄相符。-8 之後的新體積沒有量，實作者已列入「未量到」。 |
| V053-aba4d8d-3 | Medium | 已修 bf9f9f89 | 0 | `changelog.d/v053-d2-spool.md` 已進 repo，三處「見 changelog」都對得上；主表數字我重算核對相符（對照列一格差 2 KB 見 bf9f9f8-2）。受測執行檔已複製到 b-log，六個 sha256 都相符；剩下的小出入見 bf9f9f8-2。 |
| V053-aba4d8d-4 | Low | 未修 | 1 | `wait_idle` 與重試刪檔的順序沒有變。實作者稱依裁決不做，我手上的裁決節錄沒有這一條。 |
| V053-aba4d8d-5 | Low | 依裁決不處理 | — | 裁決為 `wal reset`、`session clear` 不刪落地檔。15912d0e 另補了舊版或別的 state 目錄啟動時不清殘留，README 中英兩段與規格一致。 |
| V053-aba4d8d-6 | Low | 未修 | 1 | `result_tail` 仍在 session actor 上讀檔；同上，裁決節錄沒有這一條。 |
| V053-aba4d8d-7 | Low | 已修 357489a0 | 0 | 改用 `get_meta()`，`error_code` 的來源相同，判斷結果不變。 |
| V053-aba4d8d-8 | Low | 已修 2785e28c | 0 | 測試專用方法、模擬失敗分支與兩個計數都掛上 `test-fakes`，`queued_jobs` 與 `SpoolFile::name` 已刪。帶與不帶 `test-fakes`、Linux 與 Windows 目標的 `cargo check` 都通過。 |
| V053-aba4d8d-9 | Low | 部分已修 c263ecf1；其餘未修 | 1 | console unlock 的測試已補。`v053_spool.rs` 原有的實時判定沒有改，新測試也沿用同一種輪詢。 |
| V053-aba4d8d-10 | Low | 已修 141af36f | 0 | `shutdown()` 清完檔案即交出目錄鎖，POSIX 會明確解鎖。回歸測試在沒有修正時會紅：同一行程第二次開啟會被判為已占用。 |

前輪的 High／Medium 沒有未修項目。

## B 新發現

### 審查清單逐點結果

1. **P2：本輪沒有改到讀取路徑，我沒有找到讓回應不同的輸入或時序。**
   - 357489a0 只把內部判斷改成不讀 `stdout`，RPC 回應不經過這裡。
   - `v053_spool_parity` 9 支仍逐行比對同一份 golden，全數通過。

2. **P3、P4：本輪沒有引入漏資料、卡住或無上限成長。**
   - 交出鎖之後，舊實例的建檔、刪檔、列目錄一律回錯誤。
   - 寫入執行緒在每次寫入前都先看停止旗標，正常情況下交出鎖之後不會再有檔案操作；卡住超過 2 秒的情況見 bf9f9f8-1。
   - 測試用計數改成條件編譯，不影響產品路徑。

3. **P5：刪檔條件沒有放寬；停止後的鎖窗口已關。**
   - 停止順序是清檔、交出目錄鎖，之後才釋放實例鎖，接手的 daemon 一定拿得到目錄鎖。
   - 舊實例交出鎖之後不再刪檔；前後實例的檔名標記也不同。
   - 啟動清理的條件（名稱完全符合、本人擁有、一般檔案）沒有動。

4. **P7：沒有多留內容。**
   - 新測試確認 attach 與重開機後各送一次解鎖密碼、DUT 回顯；WAL 已遮蔽，落地檔不含密碼且每行都在 WAL RX 裡。
   - `wal reset`、`session clear` 之後檔案仍在，屬已裁決事項，文件已寫明。

### 實際執行的命令與最後一行

cargo 與 pytest 都經 `light-slot`，執行檔在指定的 `CARGO_TARGET_DIR`。本次 diff 修改的 Python 測試檔只有 `tests/contract_blackbox/slice21/test_state_file_compat.py`，已實跑。

| 命令 | 最後一行 |
|---|---|
| `cargo test --locked -p sw-pal --features test-fakes --test spool_fs` | `test result: ok. 12 passed; 0 failed` |
| `cargo test --locked -p sw-core --features test-fakes --test v053_spool --test v053_spool_parity --test v053_spool_mem` | 24、1、9 passed；最後一行 `test result: ok. 9 passed; 0 failed; … finished in 15.96s` |
| 同上 `--test v053_spool -- p7_ p5_`，連跑 30 次（load 約 10） | 30 次皆 `test result: ok. 9 passed; 0 failed` |
| `cargo test --locked -p sw-daemon --features test-fakes --test v053_spool_rpc` | `test result: ok. 2 passed; 0 failed; … finished in 16.11s` |
| `cargo test --locked -p sw-core --features test-fakes --test i355_orphan_input --test session_core_console --test capture_p7` | 15、50、37 passed；最後一行 `test result: ok. 37 passed; 0 failed` |
| `cargo check --locked -p sw-pal -p sw-core -p sw-daemon`（不帶 feature；另加 `--tests`） | 兩次皆 `Finished dev profile`，rc=0 |
| `cargo check --locked -p sw-pal -p sw-core -p sw-daemon --tests --features test-fakes`（Linux；另加 `--target x86_64-pc-windows-gnu`） | 兩次皆 `Finished dev profile`，rc=0 |
| `cargo check --locked -p sw-pal -p sw-core -p sw-daemon --target x86_64-pc-windows-gnu` | `Finished dev profile`，rc=0 |
| `cargo test --locked -p sw-cli --test endpoint_resolve`（用來重建 CLI） | `test result: ok. 48 passed; 0 failed` |
| `SERIALWRAP_CLI_EXE=<target>/debug/serialwrap SERIALWRAP_DAEMON_EXE=<target>/debug/serialwrapd SERIALWRAP_AB_LABEL=rust-linux python3 -m pytest -q tests/contract_blackbox/slice21/test_state_file_compat.py -p no:cacheprovider --basetemp=<快取目錄>` | `10 passed in 3.81s` |
| `python3 -m tools.contracts check` | `ok: true`、`findings: []` |
| `python3 scripts/rust/check_cfg_boundary.py`；`python3 tests/acceptance/regen_lock.py --check` | rc=0；`OK：L1 必要集合鎖結構正確` |
| `python3 -m policy_check --repo .` | rc=0，只有 R-19、R-22 兩項 warn |

未實跑：sw-pal、sw-core、sw-daemon 整包測試（實作者本輪也沒跑，交整合時驗）、release 建置與體積、量測台、原生 Windows。

### Finding

- **V053-bf9f9f8-1 [Low]** `crates/sw-pal/src/spool_fs.rs:84-93`、`crates/sw-pal/src/spool_fs/posix.rs:184,224` — 「交出後不再建立、刪除」的檢查與實際操作不在同一個臨界區。
  - 情境：寫入執行緒卡在慢磁碟的建檔呼叫超過 2 秒，`shutdown()` 逾時後清檔並交出鎖，建檔在這之後才完成。
  - 結果：目錄裡多一個舊實例名稱的檔，要等接手的 daemon 停止或下次啟動才清；內容不超出 WAL，也不會碰到新 daemon 的檔。我沒有實測重現。
  - 修法：在 `HeldLock` 與規格補一句「進行中的那一次操作不在保證內」。不建議把鎖包住整個操作，會讓停止卡在慢磁碟上。

- **V053-bf9f9f8-2 [Low]** `changelog.d/v053-d2-spool.md:15,37,46` — 變更紀錄有兩處小出入。
  - 「A/B 各 3 輪中位數」那一句的原始資料只在 `/tmp/sw.aRyH7u/gate/ab-trim.jsonl`，沒有進 b-log；數字我核對相符（6,716→5,396、8,488→7,016、4,276→3,540）。`bins/notrim` 已複製，資料檔沒有。
  - 對照列 0.5.2 寫 4,878 KB，原始資料的中位數是 4,880 KB。
  - 修法：把 `ab-trim.jsonl` 複製到 `d2-spool/measure/` 並在最後一行列出；4,878 改成 4,880。

- **V053-bf9f9f8-3 [Low]** `crates/sw-core/tests/v053_spool.rs:930-953` — 新測試沿用「推進假時鐘後睡 5 ms、實時 10 秒為限」的輪詢，與 aba4d8d-9 同一類。
  - 連跑 30 次沒有失敗。
  - 修法：併入 aba4d8d-9 一起處理，改用測試台的靜止等待。

沒有 High／Medium。

## 既有碼待辦（不計入結論）

- `crates/sw-daemon/src/service.rs:840-842`：個別 session 的 route 逾時被當成「查無」而走 fallback，與 aba4d8d-6 併看。
- `crates/sw-core/src/uart_bridge.rs` 的未使用方法警告（`append_with_clock` 等）仍在。
- CPU 守門的基準第 2 輪 load 為 10.4，略高於 brief 的「load ≤10 可用」。變更紀錄已照實寫；去掉這一輪，其餘 4 輪的比值仍都在 1.05 以內。

## 對裁決的異議（不計入結論）

- 前輪對 P1 的異議仍在，本輪沒有新的裁決：`SERIALWRAP_WAL_DIR` 指到別的磁碟時，落地檔仍寫在 `<state_dir>/spool/`。
  - 失敗情境：使用者把 WAL 放到加密磁碟，修正後 capture 與大輸出卻落在主磁碟的 state 目錄；被強制終止時會留到下次啟動。
  - 這與 P7「不得出現修正前不會寫進磁碟的內容」在分磁碟的設定下衝突。
  - 建議擇一：落地目錄跟著 WAL 目錄、提供關閉落地的設定、或在規格寫明限制。實作者已列入 SPEC-GAPS 等裁決。

結論：可放行