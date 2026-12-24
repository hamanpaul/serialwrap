> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

> **更正：codex 額度用完，本次實際審查者為 claude-fable-5-2**（2026-12-24 編排者依額度調派）

## A 前輪 finding 核對

無（第 1 輪，沒有前輪報告）。

## B 新發現

程式本身（`heap.rs`、子行程路徑、授權清單與守門）沒有找到缺陷，必跑測試全綠。擋放行的是 M6 三項門檻未達，而且分支仍啟用配置器。

### 審查清單逐點結果

**0. 登記**：未列為 finding，待登記清單放在「既有碼待辦」。

**1. `heap.rs` 的 unsafe、TLS、跨執行緒釋放、`realloc` 跨級**：逐塊核對，沒有缺陷。
- 持鎖期間只呼叫 dlmalloc 0.2.14 的 `c_memalign`／`c_free`／`c_realloc`，這三個路徑沒有會觸發的斷言。套件的 `debug_assert!` 是自訂巨集，要開 `debug` feature 才生效，本案沒開。
- 快取放在常數初始化、沒有解構子的 TLS；首次使用先標成直接走 heap 再登記，登記期間不會重入。
- 執行緒結束時歸還後一律直接走 heap；std 自己的 `pthread_key` 解構函式不論排在前後都安全。
- 跨執行緒釋放進釋放者的快取，受 4 KiB 上限約束。
- `realloc` 同級原地返回，兩邊都是大區塊走 `c_realloc`，其餘另配再搬；對齊超過 16 一律另配再搬。
- 產品碼沒有 atomic，同步只靠 `Mutex` 與 `OnceLock`，兩者上鎖都不配置。
- repo 內沒有 `libc::malloc`／`free` 與 Rust 配置器混用的地方。
- 紅燈提交之後測試沒有被削弱：`heap_stress` 步數由 15,000 加到 60,000，fork 測試改成每輪核對計數；`class_of` 少掉的兩列（對齊 32）改由「大對齊區塊不得進快取」的斷言涵蓋。

**2. fork 與 `posix_spawn`**：exec 前不配置，沒有死結路徑。
- 有 `pre_exec` 的四處：`process/posix.rs:91`、`process/handler_posix.rs:191`、`process_tunnel/posix.rs:48`、`sysenv/posix.rs:313`（最後一處只在 test-fakes）。closure 與它們呼叫的 `mark_inherited_fds_cloexec`、`reset_signals`、`exec` 都只做系統呼叫。
- 沒有 `pre_exec` 的路徑（`call_foreground`、`run_bytes`、`run_bytes_merged`）：`env_clear()` 加不含斜線的程式名時 std 會退回 fork＋exec，其餘走 `posix_spawn`。std 子行程端的 `do_exec` 不配置。這點我是對 nightly 的 rust-src 核對，本機沒有 1.96.1 的原始碼。
- repo 內沒有 `libc::fork`／`daemon`／`system`／`popen`。
- 唯一的非同步 handler 是 `record_sigint`，只寫 atomic。
- heap 鎖只在 `Heap` 的三個方法內持有，裡面沒有 panic、log 或 backtrace；配置失敗由 `handle_alloc_error` 直接 abort，不經 panic hook。

**3. 授權清單**：涵蓋完整，守門有效。
- 我用 `cargo tree --locked -e normal` 對三個 target（linux-gnu、windows-gnu、windows-msvc）各自對照：29 個對 29 個，沒有差異。
- `nm` 核對：CLI 內 dlmalloc／heap 符號 0 個，daemon 20 個，改動前的 daemon 0 個。
- 建包時逐位元組比對；版本根的清單列在 `SHA256SUMS`；Rust 端 `setup` 的驗證與 `tools/stage3/retirement.py` 都是「檔案必須列在 SHA256SUMS」的通用規則，沒有固定白名單會衝突。
- `release.yml` 的 Windows 建包沒有用 `-PrebuiltBinDir`，走完整比對。繞過情境只有一個，列為 Low（第 5 項）。

**4. 量測**：方法公平，數字與結論一致。
- 我用 `measure/` 的原始樣本重算，逐項與回報相同。
- 兩份執行檔用同一組旗標建置，交錯順序、load 作廢規則與「第 7、8 輪合併不挑輪」都在量測前寫下；候選執行檔記錄為 `78d1dd15`，之後只改 changelog。
- 全速 RX 的敏感度：

  | 算法 | 比值 |
  |---|---:|
  | 合併中位數（量測前定下的判定） | 1.130 |
  | 逐輪配對的中位數 | 1.097 |
  | 只看前 6 輪 | 1.087 |
  | 放寬級距那組的對照 | 1.109 |

  判定依事前規則是未達。候選各輪落在 108.6～124.4，離散比門檻餘裕大。
- 放寬級距的實驗確實只改了 `CLASSES` 64、`MAX_SMALL` 1024，結果 1.283。
- Miri 用的三份複本我都比對過：真 dlmalloc 版的 `heap.rs` 與 `78d1dd15` 相同，dlmalloc 複本只多 4 行初始化；libc 後端版只換了後端。13 個配置器突變與 3 個 fork 突變都轉紅。

**5. 實跑**（HEAD `960c082c`，工作樹前後都乾淨）：

| 命令 | 最後一行／結果 |
|---|---|
| `heavy-slot … cargo test --locked -p sw-pal --features test-fakes --no-fail-fast` | 40 個執行檔合計 501 passed、0 failed、41 ignored，rc=0 |
| 其中 heap 單元測試 | 14 個全部 ok |
| 其中 `heap_stress` | `test result: ok. 3 passed; 0 failed; 0 ignored` |
| 其中 `alloc_fork_safety` | `test result: ok. 1 passed; 0 failed; 0 ignored` |
| `heavy-slot … cargo check --locked --target x86_64-pc-windows-gnu --workspace --all-features` | `Finished dev profile … in 8.78s`，rc=0 |
| `python3 -m policy_check --repo .` | `133 code(s) across 2 namespace(s) documented.`，rc=0 |
| `python3 -m tools.contracts check` | `"findings":[],"ok":true`，rc=0 |
| `light-slot python3 -m pytest -q tests/test_rust_allocator_guards.py tests/test_rust_third_party_licenses.py` | `35 passed in 6.86s` |
| `light-slot … tests/test_resource_markers.py tests/test_stage3_ab_pair_builder.py` | `89 passed in 160.44s` |
| `light-slot … tests/test_stage3_ab_pair_adapter.py tests/test_slice21_identity_pair.py` | `26 passed in 20.18s` |
| `light-slot … tests/test_stage3_daemon_identity.py tests/test_stage3_ab_pair_runtime.py` | `29 passed, 2 skipped in 1.03s` |
| `heavy-slot … pytest -q tests/test_rust_mkbundle.py` | `56 passed in 121.75s` |
| `heavy-slot … pytest -q tests/test_stage3_retirement_posix.py --deselect …::test_stage3_b_l15_formal_path_e2e` | `16 passed, 1 deselected in 156.08s` |

沒有驗證到的部分：
- 2 個 skip 是 `test_stage3_ab_pair_runtime.py` 需要真實輸入的環境變數，不算通過。
- 黑箱 slice21、slice22、p7 與禁止節衝突，至今沒有人跑過；新配置器下的真 daemon 只有量測台、sw-daemon 整合測試與建包測試涵蓋，待 CI。
- 兩支新的 `core_portable` pytest 沒有在原生 Windows 實跑。
- sw-daemon `--all-features` 我沒有重跑，實作者回報的 2 個失敗未複核。

### Findings

三項 Medium 連動，修法二擇一：(a) 依 12.12 停損刪掉 `main.rs:13-15` 的宣告，三項同時消失，連帶要改 `tests/test_rust_allocator_guards.py` 的兩支 M1 測試、changelog 與相依表說明；(b) 取得裁決，把例外與判定用的 profile 寫進 `rulings/v053.md`。

**V053-960c082-1** [Medium] `crates/sw-daemon/src/main.rs:13-15` — M6 的 CPU 門檻未達，12.12 的停損條件成立，但配置器仍啟用。
- 情境：8 路全速 RX，改動前 `d8bb1bb2` 與改動後 `78d1dd15` 交錯 8 輪，1 個樣本作廢。
- 預期 ≤1.1 倍；實際 102.44 → 115.74 ms/MB，1.130 倍。放寬級距後是 1.283，更差。
- 修法：見上方 (a) 或 (b)。

**V053-960c082-2** [Medium] `crates/sw-daemon/src/main.rs:13-15` — M6 的 8 session 匿名記憶體門檻未達。
- 情境：8 session READY 後閒置 5 秒，3 輪交錯。
- 預期 ≤0.65 倍（≤8,413 KB）；實際 12,944 → 9,856 KB，0.761 倍。
- 修法：同上；選 (b) 時請一併裁定 D1 合併前適用哪一條線（見異議節）。

**V053-960c082-3** [Medium] `crates/sw-daemon/src/main.rs:13-15` — M6 的執行檔體積門檻未達。
- 情境：預設 release profile，`objcopy --strip-all` 後比較。
- 預期增加 ≤45,000 bytes；實際 7,658,984 → 7,725,184，增加 66,200 bytes。
- 修法：同上；選 (b) 時請裁定判定用的 profile。

**V053-960c082-4** [Low] `tests/test_rust_allocator_guards.py:133` — M4 的靜態守門有三個掃不到的寫法，目前產品碼沒有踩到。
- `CommandExt::pre_exec(&mut cmd, f)` 這種不帶點號的呼叫。
- `libc::daemon`／`system`／`popen`。
- std 的 fork 退路（`env_clear()` 加不含斜線的程式名）沒有進 `alloc_fork_safety` 的五種路徑。
- 修法：`SITE` 補上這幾個樣式；fork 測試加一輪 `call_foreground` 或帶 env 的 `run`。

**V053-960c082-5** [Low] `scripts/rust/mkbundle-windows.ps1:331` — `-PrebuiltBinDir` 路徑只用 `--lock-only` 核對。
- 情境：把只在測試用的相依改成正式相依時 `Cargo.lock` 不變，摘要仍相符，舊清單會被放進安裝包。
- 影響有限：`release.yml` 與 pytest 都做完整比對。
- 修法：在腳本說明寫明這個限制，或該路徑有 cargo 時也做完整比對。

**V053-960c082-6** [Low] `crates/sw-pal/src/heap.rs:395-402` — `alloc_zeroed` 對所有大小都再清零一次。
- dlmalloc 對剛由 `mmap` 取得的區塊本來可以略過清零；現在大塊的清零配置會把每一頁都寫過。
- 對 RSS 與 CPU 的實際影響我沒有量，只是追 M6 差距時的一個線索。
- 修法：大區塊改在持鎖時呼叫 `Dlmalloc::calloc`（它不核對大小），同時放寬 `test_heap_paths_cannot_panic` 的 `c_` 前綴規則，並重新量測。

**V053-960c082-7** [Low] `crates/sw-pal/src/heap.rs:180-190` — libc 後端的多執行緒隨機測試在 Miri 的 Stacked Borrows 下不過（Tree Borrows 過）。
- 原因是快取沿用釋放者傳入的指標，該模型下它只涵蓋請求的大小，不是整級。沒有實際執行時的失敗情境。
- 修法：收進快取時 `expose_provenance`，取出時 `with_exposed_provenance_mut` 還原。

## 既有碼待辦（不計入結論）

**待登記節點**（由編排者整合時處理）
- `sw-pal::heap::linux::tests::` 14 個：`class_table_covers_boundaries`、`every_size_and_alignment_is_usable`、`realloc_across_classes_keeps_contents`、`warm_small_blocks_never_lock`、`refill_batches_blocks_under_one_lock`、`cache_never_exceeds_budget`、`cross_thread_frees_respect_budget`、`finished_threads_leave_nothing_behind`、`blocks_outlive_their_thread`、`frees_after_retirement_go_straight_to_the_heap`、`exhausted_heap_returns_null_and_recovers`、`failed_realloc_keeps_the_original_block`、`impossible_sizes_return_null`、`without_exit_hook_the_cache_stays_empty`
- `heap_stress::` 3 個：`random_operations_across_threads_keep_every_byte`、`impossible_reservation_is_an_error_not_a_crash`、`unhandled_exhaustion_aborts_through_handle_alloc_error`
- `alloc_fork_safety::children_do_not_touch_the_heap_before_exec`
- pytest：`tests/test_rust_allocator_guards.py`（18）、`tests/test_rust_third_party_licenses.py`（17）、`tests/test_rust_mkbundle.py::test_windows_stage2_validator_requires_the_license_list[missing|edited]`、`tests/test_rust_mkbundle.py::test_bundle_carries_the_license_list`

**其他**
- sw-daemon 的 `handoff_stop` 兩項在一般 target 缺前置而失敗（實作者回報 `d8bb1bb2` 上相同）。
- sw-daemon 測試會在 `crates/sw-daemon/b-log/` 留下記錄檔。
- dlmalloc 0.2.14 在 4 處讀到未初始化的區塊標頭，未修改版在 Miri 下是紅的；屬上游套件。
- Rust 標準函式庫內含的相依與 MinGW runtime 不在 `Cargo.lock`，清單只附一段說明。

## 對裁決的異議（不計入結論）

- **M6 的記憶體 0.65**：裁決引用的 7,732 → 4,304 KB（0.557）是「模擬 D1 之後」的量測。同一份研究對現在的產品碼量到 13,636 → 9,440 KB（0.692），12.12 對現在的產品碼訂的線是 ≤10,300 KB。本分支的基底還沒有 D1，實測 9,856 KB 過 12.12 的線、不過 0.65。D1 合併前 0.65 做不到；建議明訂 D1 前用 12.12 的線，D1 合併後再以 0.65（或 ≤4,500 KB）重量。
- **M6 的體積 45 KB**：依據的研究值 36,616～42,680 bytes 是 fat LTO、ICF、size 最佳化的設定。預設 release profile 是 +66,200；實作者以 S5 候選設定量到 +18,200（`s`）與 +23,944（`z`）。門檻與量測用的 profile 不同，建議裁定以 S5 定案後的設定判定。
- **CPU 停損**：不提異議。依事前規則是未達；要核准例外的話，佐證是 921600 baud 下 1.003，以及使用者態指令數沒有增加、多出來的是 context switch（全速 RX 1.12 倍、16 KB 命令 1.42 倍）。

結論：需修正
