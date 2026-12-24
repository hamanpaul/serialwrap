# 發布執行檔的建置設定與量測（0.5.3 E4）

對應 0.5.3 裁決「執行檔瘦身」R3、R5～R9。第 3 節的量測規則在量測開始前就已提交（commit `3b35a849`），結果出來後沒有改過；本輪只動了其中一處（R8 的取出方式由 `git archive` 改為 `git clone`，原因見第 8 節與審查項 V053-16bb798-3），並在該處標明。其餘各節是實際設定與量到的結果。

## 1. 結論

- **建置設定（R7）已定案**：fat LTO、`codegen-units = 1`、分 crate 最佳化等級、ICF、RELR；`panic` 維持 `unwind`。符號版本需求不高於 0.5.2 的安裝包，由建包時的核對器檢查。
- **R5 全部 13 列通過**（對起點 `c2e16004` 的 release 建置累計，每列 7 輪有效交錯取樣，沒有作廢輪）：六個 CPU 列加 Unicode 最壞情況的中位數比值為 0.975～1.028（門檻 1.10）；啟動時間 0.996、1.002（門檻 1.05）；閒置記憶體 0.793～1.018（門檻 1.05）。
- **體積：CLI 達標，Linux daemon 與 Windows daemon 未達標**（第 5 節）。`scripts/rust/bench_v053/size_limits.json` 因此維持 `warn`（R9：達標才改 `fail`），上限數字沒有動。
- **R8 可重現**：同一 commit 在兩個不同名稱、不同深度的目錄各建一次，剝除後的執行檔、分離的除錯符號檔與 `SYMBOLS.json` 逐位元組相同（第 8 節）。審查第 1 輪發現的不可重現（除錯資訊寫入絕對工作樹路徑）已修。
- 目前的建置設定是「速度優先」的暫定值：`sw-core` 用 `opt-level = 2`，比 `sw-core` 用 `s` 的 daemon 多約 694 KB。之後的效能項目會改寫 `sw-core` 的熱路徑，屆時由編排者另開一項把 `sw-core` 調回 `s` 並重量（第 6 節列出每個選項的體積與 CPU 代價，第 11 節列出目前最熱的函式）。

## 2. 建置設定（R7）

| 項目 | 設定 | 位置 |
|---|---|---|
| LTO | `lto = "fat"` | `Cargo.toml` `[profile.release]` |
| 編譯單元 | `codegen-units = 1`（起點就已是 1，這一項沒有增量） | 同上 |
| 最佳化等級 | 預設 `"z"`；`sw-proto` 用 `3`；`sw-core` 用 `2`；`regex-automata`、`regex-syntax`、`aho-corasick`、`memchr`、`fancy-regex` 用 `"s"` | `[profile.release.package.*]`；`tests/test_release_link_profile.py::test_per_crate_opt_levels_are_the_measured_ones` 釘住 |
| `panic` | **維持 `unwind`**（op lane 靠 unwind 攔 panic）；整個 repo 不得出現 `panic = "abort"` | 守門：`tests/test_release_link_profile.py` |
| ICF | `-C link-arg=-Wl,--icf=all` | `.cargo/config.toml` 的 `[target.x86_64-unknown-linux-gnu]`（只給 Linux 目標） |
| RELR | `-C link-arg=-Wl,-z,pack-relative-relocs` | 同上 |
| 路徑 remap | `--remap-path-prefix=<工作樹>=/workspace`、`--remap-path-prefix=<target 目錄>=/target` | `mkbundle.sh`（正式候選）與 `mkbundle-windows.ps1` 的每一次 cargo 呼叫，以 `--config target.<host>.rustflags=[…]` 傳入 |

**連結器**：rustc 1.96 在 x86_64 Linux 預設用隨工具鏈附的 `rust-lld`（`.comment` 為 `Linker: LLD`）。本機與 CI 主機（`dtolnay/rust-toolchain@1.96.1`）用的是同一個連結器，ICF 與 RELR 不依賴系統的 `ld`。

**旗標為什麼放 `.cargo/config.toml`，不放 `build.rs`**：平台 cfg 邊界（`scripts/rust/check_cfg_boundary.py`）只允許 `sw-pal` 有 build script。代價是 `RUSTFLAGS` 環境變數會整個蓋掉設定檔的 `rustflags`（覆蓋率流程就會設），所以建包時由 `scripts/rust/check_link_profile.py` 核對 RELR 確實生效，出貨路徑不會在沒有這兩個旗標的情況下默默過關。

**路徑 remap 為什麼用 `--config target.<host>.rustflags`**：它與 `.cargo/config.toml` 的 `rustflags` 陣列是「合併」，ICF 與 RELR 因此保留；`build.rustflags` 的優先序較低，會被蓋掉。cargo 1.96.1 的 `trim-paths` 尚未穩定，所以不用它。`-C metadata` 與目錄無關，兩個目錄的符號雜湊相同。

**ICF 用 `all` 而不是 `safe`**：rustc 不輸出 `.llvm_addrsig`，`--icf=safe` 一個都折疊不了（實測大小與不開相同：daemon 5,365,232、CLI 3,588,072 不變）。`all` 的風險是「以函式位址或唯讀靜態變數位址判斷身分」的程式碼，在 repo 內逐一檢查過：非測試碼只有 `Arc::ptr_eq`（比的是堆積配置，不是函式或靜態變數；`sw-core/src/session_manager.rs`、`uart_bridge.rs`）與把函式位址交給 `sigaction` 安裝（不比較）；`std::ptr::eq` 在產品碼有 5 處（`sw-core/src/uart_bridge.rs`），比的都是 `Arc` 指到的堆積物件，不是函式或唯讀靜態變數；其餘在 `test-fakes` 的追蹤器（`sw-pal/src/fakes/settle.rs`）。沒有比較函式指標、`fn_addr_eq`、`Waker::will_wake` 的地方。ICF 的另一個副作用在除錯：位元組相同的函式被折疊成同一個位址，符號化時同一個位址只會對到其中一個名稱（第 8 節的 `addr2line` 範例有一個這樣的位址）。

**RELR 與最低支援的 glibc**：RELR 需要 glibc 2.36 以上的動態載入器；安裝包本來就要求 glibc 2.39 以上（`install.sh` 的 `MIN_GLIBC`），連結時 lld 會加上 `GLIBC_ABI_DT_RELR` 的版本需求，核對器只在 0.5.2 基準的 glibc 不低於 2.36 時放行這個標記。本機就是最低支援的 glibc 2.39，第 9 節的冒煙測試在這台機器上實際啟動了帶 RELR 的 daemon 與 CLI。

**Windows**：ICF 與 RELR 是 ELF／lld 的旗標，不適用 PE（`x86_64-pc-windows-gnu` 預設用 mingw 的 `ld`）；Windows 只得到 fat LTO 與分 crate 最佳化等級。

### 為什麼不是裁決原訂的「`sw-proto`、`sw-core` 用 `s`」

裁決 R7 原訂 `sw-proto`、`sw-core` 用 `"s"`、其餘用 `"z"`。照這個設定建（第 4 節步驟 5），R5 的 CPU 列過不了：大量事件規則為起點的 1.40 倍、131,072 字元視窗 1.11～1.17 倍、長行 1.16～1.18 倍。R5 的 CPU 上限優先於體積（R6：不得以放寬門檻收場），所以逐步把造成超標的 crate 調高，並如實回報體積缺口：

1. regex 搜尋迴圈（`regex-automata`、`regex-syntax`、`aho-corasick`、`memchr`、`fancy-regex`）`"z"` → `"s"`：大量事件規則由 1.40 倍降到 1.04～1.06 倍，daemon 反而少 20 KB；視窗與長行仍是 1.17～1.23 倍。
2. `sw-proto`（文字正規化熱路徑：`pycompat` 的 `strip_ansi`／`clean_text`／`to_printable`、`pyjson::dump_str`）`"s"` → `3`：視窗 1.089、長行 1.112（3 輪），daemon 多 158,376 位元組；`sw-proto` 用 `2` 則長行 1.123、16 KB 命令 1.292，不如 `3`。
3. `sw-core`（`mask_human_secret_state` 與視窗維護）`"s"` → `2`：只調 `sw-proto` 時完整量測（7 輪）視窗 1.141、長行 1.123 仍超標；調到 2 後降到約 1.03（第 7 節），daemon 多 694,376 位元組。

## 3. 量測規則（事先寫定；commit `3b35a849`）

### 對象與基準

- **起點**＝`c2e16004`（0.5.3 工作線 E2 第一項之前）的 release 建置，剝符號後的 `serialwrap`、`serialwrapd`。
- **候選**＝本分支最終的 release 建置，同樣剝符號後量。累計比較：每一列都是「候選 ÷ 起點」，不是對上一項。
- 兩邊都在 `scripts/rust/bench_v053` 的拋棄式沙箱（假板、獨立 `SERIALWRAP_*` 目錄）跑，不碰正式環境。

### 列與門檻

| 列 | 指標 | 門檻（候選 ÷ 起點） |
|---|---|---|
| 131,072 字元視窗 | 前景 4 MB 輸出的 CPU（ms/MB） | ≤ 1.10 |
| 大量事件規則 | 160 條 regex 規則、持續接收的 CPU（ms/MB） | ≤ 1.10 |
| 16 KB 命令 | 每個命令的 CPU（ms） | ≤ 1.10 |
| 持續 1 MB/s 接收 | CPU（ms/MB） | ≤ 1.10 |
| 補充：長行、Unicode 最壞、全速 20 MB | CPU（ms/MB） | ≤ 1.10（Unicode 最壞對應 R5 的「lazy DFA 反覆清快取」） |
| 啟動時間 | 0 與 8 個 session 的就緒時間（ms） | ≤ 1.05 |
| 閒置記憶體 | 0 與 8 個 session 的 RSS、匿名記憶體（KB） | ≤ 1.05 |

### 取樣與作廢

1. 每一列以 **≥ 7 輪有效** 的交錯取樣：每輪起點與候選各跑一次，先後順序逐輪對調；每列先各暖機一次，不計。
2. 作廢規則：輪內任一次的 load（跑前、跑中、跑後取樣）超過 **12**、worker 回報錯誤、缺指標、事件規則沒有全數載入或事件比對佇列丟行 → 該輪兩邊都作廢重跑。最多嘗試 14 輪；有效輪不足 7 → 該列判「證據不足」，不判通過。
3. 不事後刪離群值、不調整門檻；原始樣本逐筆存成 JSONL（含作廢的輪次與原因）。
4. 判定用「中位數比」（候選中位數 ÷ 起點中位數）；另報最差配對比值。
5. 逐項貢獻表（每個設定項加進去之後的大小與 CPU）只做 **3 輪交錯、供參考**，所有變體與起點在同一輪內各跑一次；驗收只認最終候選的完整量測（上面的 ≥ 7 輪）。
6. 超過門檻時的處理順序：先用貢獻表找出是哪一項設定造成，只調整那一項（例如把某個 crate 的 `opt-level` 改成 `s` 或 `3`）並重新量測，並如實寫出體積代價；仍不行就如實回報，不放寬門檻、不改量測方法。

### 可重現（R8）

- 同一 commit 取出到兩個不同名稱、不同深度的目錄，各用獨立的 `CARGO_TARGET_DIR`、同一個 `CARGO_HOME` 各建一次：剝除後的執行檔、符號檔與 `SYMBOLS.json` 的 SHA-256 必須全部相同（`scripts/rust/check_reproducible_build.sh`）。**本輪修改**：原文寫「用 `git archive` 展開」，但正式候選建包要求帶 `.git` 的乾淨工作樹，`git archive` 的目錄必定被拒收，改為 `git clone --no-checkout` 再 `checkout --detach`。
- 範圍：同一台機器、同一個 `CARGO_HOME`。registry 相依的原始碼路徑（panic 位置字串）含 `CARGO_HOME`，跨機器的可重現不在這一項的範圍。
- 除錯符號檔以 GNU build-id 配對，用 `addr2line` 解出行號驗證。

### CI 建置時間（推估）

不在 CI 主機實跑。以本機「乾淨 release 建置的牆鐘時間」候選 ÷ 起點的比例，乘上各 CI job 目前的建置時間，標明為**推估**。

## 4. 逐項貢獻表（3 輪交錯，供參考）

大小是 `strip --strip-all` 的複本（與 `size_limits.json` 的比較方式相同）；「增量」是這一步相對上一步的變化。CPU 欄是該步相對**起點 `c2e16004`** 的中位數比值（3 輪；同一次掃描內起點與各變體交錯，所以每個比值的基準是同一批輪次的起點）。步驟 1～5 是依 R7 一項一項加上去（以 `--config` 疊在 `Cargo.toml` 上，不改檔案）；步驟 6～8 是為了讓 R5 過關而做的調整。3 輪的雜訊約 ±5%（步驟 5 在兩次獨立掃描的視窗列是 1.107 與 1.172）。

| # | 累加的設定 | daemon | 增量 | CLI | 增量 | 視窗 | 長行 | 事件規則 | 16 KB | 全速 |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 | 起點：`opt-level 3`、thin LTO、`codegen-units 1`（e2-regex 的 `14473dff`） | 7,600,720 | — | 4,880,760 | — | — | — | — | — | — |
| 1 | + fat LTO | 7,267,136 | −333,584 | 4,701,864 | −178,896 | 0.957 | 1.014 | 0.980 | 0.986 | 0.990 |
| 2 | + `codegen-units = 1` | 同上 | 0 | 同上 | 0 | 起點已是 1，沒有增量 | | | | |
| 3 | + 分 crate 最佳化等級（預設 `z`；`sw-proto`、`sw-core` 用 `s`＝裁決原訂） | 5,365,232 | −1,901,904 | 3,588,072 | −1,113,792 | 1.158 ✗ | 1.106 ✗ | 1.391 ✗ | 1.089 | 1.120 ✗ |
| 4 | + ICF（`--icf=all`；`--icf=safe` 增量為 0） | 5,327,552 | −37,680 | 3,565,272 | −22,800 | 沒有單獨量 | | | | |
| 5 | + RELR（單獨加：daemon −125,880、CLI −103,352，與 ICF 合計相同） | 5,201,672 | −125,880 | 3,461,920 | −103,352 | 1.107 ✗ | 1.179 ✗ | 1.404 ✗ | 1.113 ✗ | 1.091 |
| 6 | + regex 搜尋相關 5 個 crate `z` → `s` | 5,181,344 | −20,328 | 3,457,240 | −4,680 | 1.186 ✗ | 1.234 ✗ | 1.038 | 1.087 | 1.183 ✗ |
| 7 | + `sw-proto` `s` → `3` | 5,339,720 | +158,376 | 3,594,904 | +137,664 | 1.089 | 1.112 ✗ | 1.096 | 1.042 | 1.071 |
| 8 | + `sw-core` `s` → `2`（**最終設定**，`16bb7989`） | 6,034,096 | +694,376 | 3,594,904 | 0 | 1.035 | 1.037 | — | — | 1.009 |

步驟 8 的 CPU 是 5 輪的量測（事件規則與 16 KB 命令沒有納入那一次）；完整 7 輪、13 列見第 7 節。步驟 8 的 6,034,096 是剝除符號後的複本；bundle 內的執行檔多一個 `.gnu_debuglink` 節（指向符號檔），所以第 5 節的 6,034,200 多 104 位元組。步驟 7 的 `sw-proto` 改用 `opt-level 3`，程式碼變大；CLI 也連結 `sw-proto`，所以 CLI 一併增加；`sw-core` 不在 CLI 內，所以步驟 8 的 CLI 不變。

**試過、沒有採用的**（同樣是 `strip --strip-all` 後的大小）：

| 變體 | daemon | CLI | 結果 |
|---|---:|---:|---|
| 全部 `z` + ICF + RELR | 4,769,504 | 3,399,168 | 體積達標，但沒有量 CPU。相鄰變體（`sw-proto` 用 `s`、`sw-core` 用 `z`，daemon 4,839,144）量到視窗 1.199、事件規則 1.370、16 KB 命令 1.307，都超標；全部 `z` 的熱路徑最少最佳化，推論只會更慢 |
| `sw-proto` `z`、`sw-core` `s` | 5,162,800 | 3,399,168 | CLI 不連結 `sw-core`，大小與全部 `z` 相同；沒有量 CPU |
| regex 搜尋相關 crate 用 `3` | 5,402,032 | 3,564,200 | 比 `s` 多 220,688 位元組；視窗 1.199、長行 1.216、16 KB 命令 1.133 仍超標，事件規則 1.000 |
| `sw-core` `3` | 5,961,656 | 3,461,904 | 比同配置的 `sw-core` `2`（5,861,520）多 100,136 位元組，沒有必要 |
| `sw-proto` `2` | 5,322,968 | 3,578,760 | 長行 1.123、16 KB 命令 1.292，不如 `3` |
| `-Wl,-O2` | 5,201,576 | 3,461,808 | 少 96 位元組，沒有意義 |
| `-z noseparate-code` | 5,201,672 | 3,461,920 | 大小相同 |
| `-C llvm-args=-enable-machine-outliner=always` | 5,215,512 | 3,501,120 | 反而變大 |

## 5. 最終大小與上限（R9）

| 執行檔 | 剝除後（`strip --strip-all`） | 上限 | 差距 |
|---|---:|---:|---:|
| Linux `serialwrapd` | 6,034,096 | 5,067,526 | +966,570（+19.1%）✗ |
| Linux `serialwrap` | 3,594,904 | 3,610,910 | −16,006（−0.4%）✓ |
| Windows `serialwrapd.exe` | 5,798,400 | 5,068,700 | +729,700（+14.4%）✗ |
| Windows `serialwrap.exe` | 3,410,944 | 3,623,257 | −212,313（−5.9%）✓ |

- 安裝包內的 Linux 檔案各多 104 位元組（6,034,200、3,595,008）：剝除後另加指向除錯符號檔的 `.gnu_debuglink` 節。上限以 `strip --strip-all` 的複本比較，與 `size_limits.json` 的 `strip_cmd` 相同。
- `size_limits.json` 的 `mode` 維持 `warn`：Linux daemon 與 Windows daemon 未達標，達標才改 `fail`；上限數字沒有調。
- Linux 的大小量自本項定案後，`check_reproducible_build.sh` 兩個全新目錄之中第一個目錄實建的 release bundle；Windows 是同一個 commit 的 `x86_64-pc-windows-gnu` 交叉編譯（只為量大小；Windows 的正式 bundle 由 `mkbundle-windows.ps1` 在 Windows 建，這裡沒有實跑，也沒有真實 Windows bundle 的大小）。
- 與第 1 輪量測用的建置（`16bb7989`）的差別只有 `--remap-path-prefix`。比對結果：兩者的檔案大小與各節區大小完全相同；daemon 的 `.rodata`、`.gcc_except_table` 內容逐位元組相同，`.text` 有 142 位元組不同（分散在 63 個 4 KiB 頁，例如一個極小函式的序言是 `push rbp; mov rbp,rsp` 而不是 `push rax`，以及 `int3` 填補位置），`.eh_frame`、`.data.rel.ro` 內容隨之不同。原因沒有查明（推測是路徑字串改變影響 LLVM 的同分決勝）。因為 R5 量的是未 remap 的 `16bb7989` 建置，這一輪另以 remap 後的建置補量了三個最敏感的列（第 7 節末）。

**節區大小（剝除後的 daemon）**

| 節區 | 大小 |
|---|---:|
| `.text` | 4,760,261 |
| `.eh_frame` | 480,744 |
| `.rodata` | 426,708 |
| `.gcc_except_table` | 195,992 |
| `.data.rel.ro` | 91,480 |
| `.eh_frame_hdr` | 54,532 |
| `.bss` | 9,009 |
| `.dynsym` | 4,656 |
| `.rela.dyn` | 4,608 |
| `.data` | 4,184 |

**符號版本需求**：daemon 的 `readelf -V` 顯示 GLIBC 版本最高 2.39、GCC 最高 4.2.0，另有 `GLIBC_ABI_DT_RELR`；daemon 與 CLI 都由建包核對器與 0.5.2 安裝包的基準比對，皆通過。

## 6. daemon 超過上限的缺口與可省的選項

Linux daemon 超出上限 966,570 位元組（19.1%），Windows daemon 超出 729,700 位元組（14.4%）。依指示不動 `perf`（字面前置過濾，opt-3 下約 378 KB）、不放寬上限。

**最大的幾塊**（符號表內程式碼合計 4,761,183 位元組；fat LTO 下許多小函式已被內嵌進呼叫者）

| 大小 | 函式 |
|---:|---|
| 127,609 | `sw_daemon::service::Service::dispatch` |
| 101,013 | `sw_daemon::daemon_main::run_inner` |
| 83,405 | `sw_core::session_core::SessionCore::handle_request_rest` |
| 40,101 | `sw_core::session_core::SessionCore::dispatch_event` |
| 39,242 | `sw_core::op_runner::run_command` |
| 37,602 | `sw_core::session_manager::Shared::update_devices` |
| 34,231 | `sw_core::session_manager::Shared::create_session_locked` |
| 29,996 | `std::sys::backtrace::__rust_begin_short_backtrace` |
| 29,106 | `<sw_core::session_manager::ManagerExec as sw_core::actor::EffectExecutor>::execute` |
| 28,221 | `<sw_core::session_manager::ManagerExec as sw_core::actor::EffectExecutor>::execute_with_feedback` |
| 27,326 | `sw_proto::config_types::load_profiles` |
| 24,398 | `sw_core::session_manager::Shared::bootstrap_sessions` |

**依 crate 彙整的程式碼大小**（以符號名稱的第一段歸類；trait 實作與泛型實例化歸給名稱中的第一個 crate，是近似值）

| crate | 大小 | 占符號表程式碼 |
|---|---:|---:|
| `sw_core` | 1,809,905 | 38.0% |
| `core` | 646,666 | 13.6% |
| `sw_daemon` | 302,427 | 6.4% |
| `sw_proto` | 300,575 | 6.3% |
| `std` | 281,829 | 5.9% |
| `crossbeam_channel` | 197,408 | 4.1% |
| `sw_pal` | 190,353 | 4.0% |
| `alloc` | 178,893 | 3.8% |
| `regex_automata` | 173,994 | 3.7% |
| `hashbrown` | 115,297 | 2.4% |
| `aho_corasick` | 108,198 | 2.3% |
| `regex_syntax` | 104,476 | 2.2% |
| `yaml_rust2` | 80,575 | 1.7% |
| `fancy_regex` | 59,164 | 1.2% |

**可省的選項與代價**（daemon，Linux；體積皆為實測的同配置差）

| 選項 | 體積 | CPU 代價（R5） | 結論 |
|---|---:|---|---|
| `sw-core` `2` → `s` | −694,376 | 視窗 1.141、長行 1.123（7 輪），超標 | **預定的下一項**：熱路徑（第 11 節）改寫後再調回並重量 |
| `sw-proto` `3` → `s` | −158,376 | 視窗 1.19～1.22、長行 1.17～1.23，超標 | 不採用，除非 `pycompat` 熱路徑改寫 |
| regex 搜尋相關 5 個 crate `s` → `z` | 約 −20,000 | 事件規則約 1.40，超標 | 不採用 |
| 全部 `z` | 到 4,769,504 | 相鄰變體視窗 1.199、事件規則 1.370、16 KB 命令 1.307 | 體積是唯一達標的配置，但 CPU 不過 |
| 拿掉 `perf` | 約 −378,000 | — | 依指示不動 |
| `panic = "abort"` | 約 −731,000（`.eh_frame` 480,744 + `.gcc_except_table` 195,992 + `.eh_frame_hdr` 54,532） | — | R7 禁止：op lane 靠 unwind 攔 panic |
| 程式碼層：巨型分派函式（`Service::dispatch` 127 KB、`run_inner` 101 KB、`handle_request_rest` 83 KB）、`crossbeam_channel`（197 KB）、`yaml_rust2`（81 KB） | 未量 | 無 | 屬功能／相依項目，不在這一項的範圍 |

即使 `sw-core` 與 `sw-proto` 都回到 `s`（連同 regex `s`、ICF、RELR 為 5,181,344），仍比上限多 113,818 位元組（2.2%），所以光靠調回 `sw-core` 的最佳化等級不夠，還需要程式碼層的瘦身（上表最後一列）。

## 7. R5 累計量測（對起點 `c2e16004`，每列 7 輪有效）

起點與候選都在拋棄式沙箱（假板）跑，每輪起點與候選各一次、先後順序逐輪對調、每列先各暖機一次；沒有作廢輪（最多 14 輪的額度一輪也沒用到）；實測期間 load 最高 10.37（作廢門檻 12）。候選是 `16bb7989` 的 release 建置（daemon `444ba8be97fe`、CLI `10799a7138b6`，剝除後的 SHA-256 前 12 位）。

| 列 | 單位 | 有效輪 | 起點中位數 | 候選中位數 | 比值（中位數） | 最差配對 | 門檻 | 判定 |
|---|---|---:|---:|---:|---:|---:|---:|---|
| 131,072 字元視窗（前景 4 MB 輸出） | ms/MB | 7 | 113.26 | 116.37 | 1.027 | 1.117 | ≤ 1.10 | 通過 |
| 長行視窗（64 KiB 一列） | ms/MB | 7 | 106.81 | 109.62 | 1.026 | 1.082 | ≤ 1.10 | 通過 |
| 大量事件規則（160 條 regex） | ms/MB | 7 | 14,140.74 | 14,541.19 | 1.028 | 1.185 | ≤ 1.10 | 通過 |
| 16 KB 命令 | ms/命令 | 7 | 8.60 | 8.74 | 1.016 | 1.062 | ≤ 1.10 | 通過 |
| 持續 1 MB/s 接收 | ms/MB | 7 | 108.72 | 105.96 | 0.975 | 1.054 | ≤ 1.10 | 通過 |
| 全速 20 MB 接收（參考列） | ms/MB | 7 | 74.29 | 76.36 | 1.028 | 1.070 | ≤ 1.10 | 通過 |
| Unicode 最壞情況（lazy DFA 反覆清快取） | ms/MB | 7 | 7,337.17 | 7,382.01 | 1.006 | 1.040 | ≤ 1.10 | 通過 |
| 啟動就緒時間，0 session | ms | 7 | 19.51 | 19.44 | 0.996 | 1.032 | ≤ 1.05 | 通過 |
| 啟動就緒時間，8 session | ms | 7 | 504.92 | 505.79 | 1.002 | 1.047 | ≤ 1.05 | 通過 |
| 閒置 RSS，0 session | KB | 7 | 8,876.00 | 7,036.00 | 0.793 | 0.804 | ≤ 1.05 | 通過 |
| 閒置匿名記憶體，0 session | KB | 7 | 1,188.00 | 1,148.00 | 0.966 | 0.970 | ≤ 1.05 | 通過 |
| 閒置 RSS，8 session | KB | 7 | 18,740.00 | 17,068.00 | 0.911 | 0.926 | ≤ 1.05 | 通過 |
| 閒置匿名記憶體，8 session | KB | 7 | 10,028.00 | 10,212.00 | 1.018 | 1.029 | ≤ 1.05 | 通過 |

- 判定用中位數比值。「最差配對」是 7 輪之中候選÷起點最大的一輪，只作參考：視窗 1.117 與大量事件規則 1.185 的單輪值超過 1.10，其餘各輪與中位數一致（事件規則 7 輪的逐輪比值是 1.029、1.024、1.020、1.044、0.817、1.107、1.185）；依第 3 節的規則不刪離群值，也不以單輪值判定。
- 閒置 RSS 較起點低（0.79、0.91）是前面各項瘦身的結果（砍掉的程式碼不再被映射）；匿名記憶體 8 session 為 1.018，在 1.05 以內。
- 第 4 節的 CPU 欄是 3 輪參考值，與這一節的 7 輪結果不同：步驟 8 的長行 1.037（5 輪）對應這裡的 1.026（7 輪）。
- 原始樣本：`final-cpu.jsonl`（證據目錄 `link-size/raw/`）。

**補充：remap 後的建置（HEAD）對起點的 3 輪確認**。R5 量的是 `16bb7989` 的建置（未 remap）；HEAD 的建置只多了 `--remap-path-prefix`，大小與節區大小完全相同，但 `.text` 有 142 位元組不同（第 5 節）。為了確認這個差異不影響 CPU，另用 HEAD 建置的 daemon（`0b971326fbc7`）對同一個起點補量三個最敏感的列，3 輪交錯（只供參考，不取代上面 7 輪的判定；第 3 節第 5 點）：

| 列 | 起點中位數 | 候選中位數 | 比值（最差配對） |
|---|---:|---:|---:|
| 131,072 字元視窗（ms/MB） | 107.35 | 114.48 | 1.066（1.084） |
| 長行視窗（ms/MB） | 104.73 | 108.40 | 1.035（1.049） |
| 大量事件規則（ms/MB） | 13,506.90 | 13,984.13 | 1.035（1.064） |

三列都在 1.10 以內。其餘列（16 KB 命令、持續接收、Unicode、啟動、記憶體）沒有以 HEAD 建置重量；它們在 7 輪量測的餘裕較大（最接近門檻的是 8 session 匿名記憶體 1.018 與 8 session 啟動時間 1.002），而兩個建置的差別只有 142 位元組的 `.text`。原始樣本：`final-remap-cpu.jsonl`。

## 8. 可重現（R8）與除錯符號檔

**命令**：`scripts/rust/check_reproducible_build.sh --ref HEAD --work <不存在的目錄>`。它在 `a/checkout-one` 與 `b/deeper/nested/checkout-two` 各 `git clone --no-checkout`＋`checkout --detach` 同一個 commit（兩個目錄名稱、深度都不同），各設獨立的 `CARGO_TARGET_DIR`、共用同一個 `CARGO_HOME`，各跑一次 `mkbundle.sh --release-bundle`，再用 `cmp` 與 SHA-256 比對剝除後的執行檔、`.debug` 與 `SYMBOLS.json`。每個目錄建包時，`mkbundle.sh` 會跑一次 `check_link_profile.py`，其中包含「`.debug` 內不得出現工作樹或 target 絕對路徑」的檢查（先解壓縮 `.debug` 再掃）。

**結果**：`check_reproducible_build: OK`（commit `61b1abf7`）；兩次冷建置各約 96 秒。

| 檔案 | SHA-256（前 16 位） |
|---|---|
| `serialwrap` | `59680f4728bf3e39` |
| `serialwrapd` | `0b971326fbc7499f` |
| `serialwrap.debug` | `8b2eb6460507d812` |
| `serialwrapd.debug` | `98050912d5abc6fb` |
| `SYMBOLS.json` | `e427ade34e60e22e` |

兩次建置的 GNU build-id 相同（`serialwrap` 為 `582b8f4e448869e4…`、`serialwrapd` 為 `b76f40ead1774dee…`）。

**第 1 輪失敗的原因**：`Cargo.toml` 設 `debug = 1`，但建包沒有 `--remap-path-prefix`，DWARF 的 `DW_AT_comp_dir` 與行表寫入絕對工作樹路徑。不同目錄的 `.debug` 內容、build-id 因此不同，進而改變 `.gnu_debuglink`、剝除後的 `serialwrapd`，以及嵌進 CLI 的程式碼指紋；而核對器只掃剝除後的執行檔，所以沒攔到。修法有二：建包的每次 cargo 呼叫都 remap 工作樹與 target 目錄（第 2 節）；核對器新增 `--debug-file`，在 Linux 先 `objcopy --decompress-debug-sections` 再掃，把路徑外洩變成建包失敗。守門測試用真的 `rustc` 與 `objcopy` 驗證「沒 remap 的 `.debug` 被拒收、有 remap 的通過」（`tests/test_release_link_profile_tools.py`）。

**`addr2line` 解行號**（用 `serialwrapd.debug`，位址取自符號表；`.debug` 的 `DW_AT_comp_dir` 為 `/workspace`）：

| 位址 | 解出 | 行表預期 |
|---|---|---|
| `0x4a1e12` | `sw_daemon::service::Service::dispatch`、`/workspace/crates/sw-daemon/src/service.rs:944` | `service.rs` 944 |
| `0x49cab0` | `/workspace/crates/sw-daemon/src/service.rs:875` | `service.rs` 875 |
| `0x4adbea` | `/workspace/crates/sw-core/src/wal.rs:841` | `wal.rs` 841 |
| 一個 ICF 折疊的位址 | 回報折疊後的其中一個名稱，行號為 `?` | ICF 的已知代價（第 2 節） |

函式的第一個位元組（序言）本來就沒有行號，`addr2line` 回 `?`；這不是缺符號。

## 9. 實建安裝包的冒煙測試

用 `mkbundle.sh --release-bundle` 實建的 bundle（第 8 節的第一個目錄，`61b1abf7`）複製成暫存安裝根，在拋棄式環境（獨立的 `HOME`、`XDG_*`、`SERIALWRAP_*` 目錄，PATH 上的 `systemctl`／`loginctl`／`sudo` 換成只記錄 argv 的假指令）跑下列步驟，結果：

| 步驟 | 結果 |
|---|---|
| `serialwrap --version` | `serialwrap 0.5.2 (code 0b971326fbc7)`，rc 0 |
| `serialwrap doctor`（daemon 尚未啟動） | rc 0；未通過的項目都是「沒有 setup、daemon 未啟動」造成：`serialwrap_on_path`、`serialwrapd_on_path`、`endpoint_reachable`、`version_pairing` |
| `serialwrap daemon start`（不帶 `--force-spawn`） | rc 2、`DAEMON_ALREADY_RUNNING_ELSEWHERE`：偵測到主機上另一個既有的 daemon，產品拒絕多開（符合預期） |
| `serialwrap daemon start --force-spawn` | rc 0，`{"ok":true,…,"warnings":["no_profiles_loaded","no_devices_found"]}` |
| `serialwrap daemon status` | rc 0，`code_fingerprint` 為 `0b971326fbc7`（與 `--version` 的 code 指紋相同） |
| `serialwrap doctor`（daemon 運作中） | rc 0；`endpoint_reachable`、`daemon_code_current`、`version_pairing` 都通過；仍未通過的是 `serialwrap_on_path`、`serialwrapd_on_path`（沒有 setup）與 `single_daemon`（主機上另有既有的 `serialwrapd`，被多開偵測抓到，符合預期） |
| `serialwrap daemon stop` | rc 0，`{"ok":true,"stopping":true}` |
| 停止後 `daemon status` | rc 2、`SOCKET_ERROR`（預期） |
| 假指令的呼叫紀錄 | 沒有任何 `systemctl`／`loginctl`／`sudo` 呼叫 |

**限制**：`install.sh`／`setup` 的成功路徑沒有在這台機器實跑：更新守門（`safety_check`）發現主機上另有 `serialwrapd`（正式環境與其他量測的 bundle daemon），以 `DEVICE_STILL_HELD` fail-closed，沒有任何狀態變更。所以安裝根是「複製 bundle」手工建立的，不是 `setup` 產生的；`doctor` 因此有上述未通過項。

## 10. CI 建置時間（推估）

**推估，不是在 CI 主機實測**。本機（24 核）各在全新的 target 目錄做乾淨 release 建置：

| 配置 | daemon | CLI | 合計牆鐘 | 合計 user CPU |
|---|---:|---:|---:|---:|
| 起點設定（`opt-level 3`、thin LTO） | 55.43 s | 26.08 s | 81.5 s | 146.4 s |
| 本項設定（fat LTO、分 crate 最佳化等級） | 65.17 s | 26.63 s | 91.8 s | 114.2 s |
| 比例（本項 ÷ 起點） | 1.18 | 1.02 | **1.13** | **0.78** |

fat LTO 把最後的程式碼生成併成單一單元，牆鐘時間比 thin LTO 長（1.13 倍）；但 `z`／`s` 的程式碼生成比 `3` 省 CPU（0.78 倍）。核心數少的 CI 主機（4 vCPU）不像本機有餘裕平行，牆鐘時間比較接近 user CPU 的比例，所以推估牆鐘比例落在 **0.9～1.15 倍**，以 1.15 倍當保守上界。換算：某個 job 的 release 建置步驟目前要 T 分鐘，估計增加 −0.1T～+0.15T。

受影響的 job（皆為 release 建置）：`release.yml` 的 `publish-linux-bundle`、`publish-windows-bundle`；`rust.yml` 的 `rust-linux-blackbox`（`mkbundle.sh --release-bundle`）、`rust-windows-hosted` 與 `rust-windows-com`（`cargo build -p sw-cli --release`，只有 CLI，比例約 1.02）。

**另一項額外成本（建議，本項未改 workflow）**：`release.yml` 的 `publish-linux-bundle` 在 `mkbundle.sh` 之前有一個「Build Rust workspace (release)」預建步驟。`mkbundle.sh --release-bundle` 現在會在每次 cargo 呼叫帶 `--config …rustflags`（路徑 remap），與預建的 fingerprint 不同，所以 mkbundle 會整個重建，預建步驟變成白做，約多一次完整 release 建置的時間（本機約 90 秒）。建議後續把該預建步驟拿掉；這一項不動 workflow（`tests/test_release_workflow.py` 依指示不跑）。

## 11. `sw-core` 最熱的函式（供後續效能項目使用，只列不改）

**只列不改**：下表是「長行」與「131,072 字元視窗」兩個情境之下，`sw-core` 最熱的 10 個函式，供之後把 `sw-core` 調回 `s` 的效能項目挑選要改寫的熱路徑。

**取樣方法**：另建一份未剝符號的 daemon（其餘設定同最終設定，只有 `sw-core` 改成 `s`，因為這正是後續項目要走的配置），在拋棄式沙箱用與 R5 相同的情境（`r5_longline`、`rx_full`）各跑一次，`perf record -F 2999 -p <daemon pid>` 附著取樣（長行 6,665 個樣本，視窗 11,419 個樣本）。這台機器的 `perf report` 解不出 daemon 的符號（只顯示各映射內的檔案偏移），所以離線處理：daemon 的位址加 `0x1000`（可執行 LOAD 段的 vaddr 與 offset 的差）換成虛擬位址，用 `nm -S` 的符號表找所屬函式，依函式彙整百分比；libc 等其他 DSO 的偏移不能套用這個換算，要分開處理。**限制**：單次取樣、沒有呼叫圖（`perf` 的 `--call-graph` 對沒有 frame pointer 的 Rust release 建置不可靠），fat LTO 下被內聯進去的函式算在宿主函式上；百分比是整個 daemon 行程所有執行緒的樣本占比，且多少有取樣誤差，只適合排序，不適合當精確預算。

| # | 長行：函式 | 占比 | 大小（B） | 視窗：函式 | 占比 | 大小（B） |
|---:|---|---:|---:|---|---:|---:|
| 1 | `uart_bridge::RxShared::mask_human_secret_state` | 5.00% | 1,384 | `uart_bridge::RxShared::mask_human_secret_state` | 6.13% | 1,384 |
| 2 | `event_engine::EventEngine::on_rx`（`RxObserver`） | 1.51% | 3,655 | `drop_in_place<MutexGuard<capture::BackgroundIndexInner>>` | 2.11% | 60 |
| 3 | `drop_in_place<MutexGuard<capture::BackgroundIndexInner>>` | 1.47% | 60 | `event_engine::EventEngine::on_rx`（`RxObserver`） | 0.88% | 3,655 |
| 4 | `command_completion::alphanumeric_end` | 0.97% | 254 | `uart_bridge::ReaderPublisher::publish_raw_rx` | 0.73% | 5,440 |
| 5 | `uart_bridge::PasswordPromptTracker::trim_line_and_check` | 0.83% | 683 | `actor::dispatch` | 0.38% | 15,030 |
| 6 | `command_completion::CandidateScreen::absorb` | 0.80% | 2,008 | `session_core::SessionCore::dispatch_event` | 0.25% | 35,461 |
| 7 | `uart_bridge::ReaderPublisher::publish_raw_rx` | 0.46% | 5,440 | `command_completion::CandidateScreen::absorb` | 0.21% | 2,008 |
| 8 | `actor::dispatch` | 0.26% | 15,030 | `command_completion::prompt_symbol_split` | 0.19% | 97 |
| 9 | `op_runner::run_command` | 0.23% | 31,484 | `uart_bridge::ReaderPublisher::publish_recorded_rx` | 0.18% | 4,291 |
| 10 | `uart_bridge::LineQuietWait::pending_batches` | 0.20% | 1,182 | `uart_bridge::PasswordPromptTracker::append_line_bytes` | 0.16% | 347 |
| | 合計 | 11.73% | | 合計 | 11.22% | |

**不屬於 `sw-core`、但占比更高的部分**（為了讓上表有比例感）：

| 項目 | 長行 | 視窗 |
|---|---:|---:|
| libc（約 24% 是 `memcmp` 的 ≤ 32 位元組路徑，以反組譯 `vpcmpnequb` 的比較尾段判定；視窗約 6%） | 40.57% | 26.38% |
| `core::str::count::do_count_chars`（字元計數） | 4.87% | 9.04% |
| `sw_proto::pyjson::dump_str` | 4.21% | 6.44% |
| `sw_proto::pycompat::strip_ansi` | 3.50% | 4.62% |
| `sw_proto::pycompat::clean_text` | 2.60% | 4.24% |

**觀察**（只描述數字，不是修改建議）：兩個情境的第 1 名都是 `mask_human_secret_state`（5.0%、6.1%），與前面把 `sw-core` 調到 `2` 才讓視窗與長行過關的結果一致；`drop_in_place<MutexGuard<BackgroundIndexInner>>` 只有 60 位元組卻占 1.5%～2.1%，是鎖的釋放路徑被頻繁呼叫；libc 的小長度 `memcmp` 在長行情境占約四分之一，因為沒有呼叫圖，呼叫者未知，這是之後效能項目最值得先查的項目。原始樣本：`B0-longline.perf.data`、`B0-window131072.perf.data`（證據目錄 `link-size/r2/`）。

## 12. 如何重現這些數字

```bash
# 1. 建包（正式候選；剝符號、核對連結設定與路徑外洩）
scripts/rust/mkbundle.sh --release-bundle --stage 2 --profile release --out <dir> --symbols-out <dir>-debug
# 2. 可重現：同一 commit 在兩個不同目錄各建一次，逐位元組比對（需要帶 .git 的儲存庫；約兩次冷建置的時間）
scripts/rust/check_reproducible_build.sh --ref HEAD --work <不存在的目錄>
# 3. 守門測試
python3 -m pytest -q tests/test_release_link_profile.py tests/test_release_link_profile_tools.py tests/test_rust_workspace_layout.py
```

R5 的量測用 repo 內 `scripts/rust/bench_v053` 的 worker（假板、獨立 `SERIALWRAP_*` 目錄），交錯與作廢規則由一支不在 repo 內的驅動腳本執行（它依第 3 節的規則逐筆寫 JSONL，原始樣本與摘要隨本項的證據保存）；這是目前的限制：驅動腳本沒有入庫，要重跑需要由證據目錄取得。
