# 發布執行檔的建置設定與量測（0.5.3 E5～E9）

本文件保留 E4 的歷史量測，並以第 13 節記錄 2026-12-27 的 E5～E9 收尾。分支起點為 `8d7a4225a`，本輪建包的程式碼為 `505ff92eb`；正式效能數字由編排者在安靜主機統一量測。

## 1. 現況

- **目前大小（2027-01-02，issue 514）**：Linux CLI 剝除後 3,594,104 bytes，離上限 16,806 bytes（本機以正式版相同的設定與路徑 remap 建置；CI 的值會差幾十 bytes）。1.0.0 之後 `setup`、退回與診斷的修正讓 CLI 一度超過上限 178 bytes；`sw-proto` 核對 Unicode 名稱表改用小型 CRC-32，不再連進 `crc32fast` 的 16 KB 查表，減少 20,272 bytes。上限沒有調整。daemon 為 5,035,072 bytes（PR 509 的 CI 值），Windows CLI 約 3.38 MB，都沒有接近上限。
- **CLI 之後還可以省的部分**（只列不改）：內嵌的兩份 skill 文件共 211,227 bytes，以 deflate 壓縮約 79,800 bytes，`sw-proto` 已有解壓程式，但需要另外設計產生與核對流程；自有型別的排序與有序表實例約 20 KB，可比照 daemon 改走共用排序。
- **E5 體積達標**：Linux daemon 剝除後 5,055,008 bytes、CLI 3,600,704 bytes；各比上限少 12,518、10,206 bytes。daemon 尚未取得期望的 100 KB 餘裕。
- **E9 改為硬門檻**：`size_limits.json` 的 `mode` 改為 `fail`，所有平台上限保持不變。這項只判體積，不能代表 E6 效能通過。
- **E6 尚待正式判定**：本輪各項最多一次參考值；16 KB 命令 1.135、console 回顯 1.170 超過 1.1，其餘六項 0.888～1.014。原 judge 的證據不足狀態保留。115200 與開機靜默期已取候選值，但重開機後缺失分支起點 bundle 與原始樣本，無有效比值。依接續指示停止效能修改，交編排者統一量測後決定。
- **E8 建置與輸出守門**：維持 fat LTO、單編譯單元、ICF、RELR、`panic = unwind`、既有剝除及符號檔流程；符號版本由正式建包核對器檢查。同一 `505ff92eb` 在指定 target 強制重編譯兩次，兩支執行檔、除錯符號與 `SYMBOLS.json` 逐位元組相同。本輪沒有跨路徑重建；第 8 節是 E4 舊 commit 的跨路徑證據。
- **歷史適用範圍**：第 3～12 節的 R5 數字、Windows 大小與函式熱點屬 E4 舊配置，不代表本次候選；第 13 節是本線的新拆解與單次參考值。沒有刪除功能、診斷、案例或放寬 judge。

## 2. 建置設定（R7）

| 項目 | 設定 | 位置 |
|---|---|---|
| LTO | `lto = "fat"` | `Cargo.toml` `[profile.release]` |
| 編譯單元 | `codegen-units = 1`（起點就已是 1，這一項沒有增量） | 同上 |
| 最佳化等級 | 預設 `"z"`；`sw-proto`、`sw-core` 同樣用 `"z"`（E5 達標，E6 正式採用待判定）；`regex-automata`、`regex-syntax`、`aho-corasick`、`memchr`、`fancy-regex` 用 `"s"` | `[profile.release.package.*]`；`tests/test_release_link_profile.py::test_per_crate_opt_levels_are_the_measured_ones` 釘住 |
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
3. `sw-core`（`mask_human_secret_state` 與視窗維護）`"s"` → `2`：只調 `sw-proto` 時完整量測（7 輪）視窗 1.141、長行 1.123 仍超標；調到 2 後為視窗 1.095、長行 1.048（第 7 節）；`"s"` 那次量測的順序沒有對調（見第 7 節末），調回 `s` 時一併重量，daemon 多 694,376 位元組。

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

## 5. 最終大小與上限（第四段；保留 E5、E9、E10～E14 歷史）

**E2 第四段目前結果（第二十四批合併之後）**

第二十四批合併後，CI 的 size-gate 回報 `serialwrapd` 剝符號後 5,078,792 B（CI 建置的值，下表是本機正式 bundle），超出上限 11,266 B。本段不改上限、最佳化等級、panic 策略、`perf` 字面過濾、輸出格式或診斷，只合併重複的泛型實例。

| Linux 執行檔 | 本段起點 `9ef1a8c47` | 候選 `a01250064` | 減少 | 上限 | 餘裕 |
|---|---:|---:|---:|---:|---:|
| `serialwrapd` | 5,079,064 | 4,984,976 | 94,088 | 5,067,526 | 82,550 |
| `serialwrap` | 3,564,840 | 3,525,184 | 39,656 | 3,610,910 | 85,726 |

候選由 `scripts/rust/mkbundle.sh --release-bundle --stage 2 --profile release` 在乾淨工作樹產生；兩欄都是正式 bundle 內執行檔的實際位元組數。daemon 低於本段目標 5,020,000。`python3 -m scripts.rust.bench_v053 size-gate --bin-dir <bundle>/bin` 結果：

```text
serialwrapd：剝符號後 4,984,976 B，上限 5,067,526 B（0.98 倍上限），未超限
serialwrap：剝符號後 3,525,184 B，上限 3,610,910 B（0.98 倍上限），未超限
```

同一提交、同一建置路徑與參數重新完整編譯後，三支執行檔（含 `serialwrap-share-client`）、三份除錯符號檔與 `SYMBOLS.json` 逐位元組相同。SHA-256：daemon `56abd1fc2f8cd1657976bed9234906bada1816e5f5bf284918cbd11c810de164`，CLI `ae27f42c1fc6e3371fc44a317747ec6fafd4139d3a361047e163317eab96342f`。這是相同環境與路徑的重建證據，未主張跨環境重建。

*增加的約 100 KB 來自哪裡*：比較基準用 `9373c8529`（bundle 內 daemon 4,974,128），不用 `e68189dcd`。後者還含第三段已刪掉的約 11 萬 B，與新增的部分互相抵銷，看不出來源；`9373c8529` 已含 `7fb5fedd9`，大小只差 2,352 B。`9373c8529` 到 `9ef1a8c47` 的節區增量：`.text` +78,624、`.eh_frame` +14,848、`.gcc_except_table` +5,016、`.rodata` +2,392、`.eh_frame_hdr` +1,888、`.data.rel.ro` +1,744。增加的主要是新功能的程式碼，字串與常數很少。符號增量前 20 項（bytes）：

| # | 增量 | 之前 | 之後 | 函式 | 來源 |
|---|---:|---:|---:|---|---|
| 1 | +14,259 | 0 | 14,259 | `sw_core::wal::WalWriter::append_locked` | `crates/sw-core/src/wal.rs:608` |
| 2 | +9,423 | 0 | 9,423 | `sw_pal::share_device::ShareDevice::check_with` | `crates/sw-pal/src/share_device.rs:94` |
| 3 | +7,307 | 130,759 | 138,066 | `std::sys::backtrace::__rust_begin_short_backtrace` | 泛型，見表後說明 |
| 4 | +6,297 | 109,942 | 116,239 | `sw_daemon::daemon_main::run_inner` | `crates/sw-daemon/src/daemon_main.rs:1442` |
| 5 | +5,800 | 0 | 5,800 | `sw_daemon::daemon_main::parse_args_tracking_share` | `crates/sw-daemon/src/daemon_main.rs:319` |
| 6 | +4,042 | 31,093 | 35,135 | `<sw_core::session_manager::ManagerExec as sw_core::actor::EffectExecutor>::execute` | `crates/sw-core/src/session_manager.rs:8803` |
| 7 | +3,448 | 0 | 3,448 | `sw_core::rx_hold::HoldState::publish` | `crates/sw-core/src/rx_hold.rs:170` |
| 8 | +2,470 | 4,376 | 6,846 | `sw_core::uart_bridge::ReaderPublisher::publish_raw_rx` | `crates/sw-core/src/uart_bridge.rs:8709` |
| 9 | +2,258 | 9,583 | 11,841 | `sw_core::session_manager::SessionManager::route_inner` | `crates/sw-core/src/session_manager.rs:9887` |
| 10 | +2,090 | 725 | 2,815 | `sw_core::file_transfer::Session::probe` | `crates/sw-core/src/file_transfer.rs:358` |
| 11 | +2,073 | 0 | 2,073 | `sw_core::session_core::SessionCore::rx_chunk` | `crates/sw-core/src/session_core.rs:8305` |
| 12 | +1,810 | 0 | 1,810 | `sw_pal::share_device::ShareDevice::bluetooth` | `crates/sw-pal/src/share_device.rs:159` |
| 13 | +1,674 | 0 | 1,674 | `sw_proto::config_usb::<impl sw_proto::config_types::RuntimeConfig>::windows_exclude_usb` | `crates/sw-proto/src/config_usb.rs:14` |
| 14 | +1,531 | 1,508 | 3,039 | `crossbeam_channel::channel::Receiver<T>::try_recv` | 泛型，見表後說明 |
| 15 | +1,489 | 0 | 1,489 | `<sw_pal::share_device::ShareSerial as sw_pal::traits::SerialBackend>::open_exclusive_cancellable` | `crates/sw-pal/src/share_device.rs:200` |
| 16 | +1,471 | 0 | 1,471 | `sw_core::event_engine::EventEngine::split_lines` | `crates/sw-core/src/event_engine/mod.rs:411` |
| 17 | +1,267 | 0 | 1,267 | `sw_core::op_runner::WrapEvidence::clean` | `crates/sw-core/src/op_runner.rs:323` |
| 18 | +1,144 | 2,455 | 3,599 | `sw_core::login_fsm::wait_step_window::{{closure}}` | `crates/sw-core/src/login_fsm.rs:839` |
| 19 | +1,119 | 0 | 1,119 | `sw_proto::config_types::RuntimeConfig::windows_device_excludes` | `crates/sw-proto/src/config_types.rs:1123` |
| 20 | +1,014 | 0 | 1,014 | `sw_core::file_transfer::Session::finish` | `crates/sw-core/src/file_transfer.rs:273` |

第 1 項主要是由 `WalWriter::append`（−14,322）搬來，不是淨增加；第 3 項是各執行緒進入點（reader、hub、actor、op runner）內嵌內容的合計，第 14 項是 `QueuedCmd` 的新實例。這些多是第二十四批的功能本體，刪減就會動到功能，所以本段改從既有的重複泛型實例下手：

1. **剩餘的自有排序改走共用索引排序**（`992d47451`）：平台層的裝置、行程、環境排序，以及 `sw-core`、`sw-proto` 各一處排序，改用只排索引的共用函式。共用函式本身由標準庫的不穩定排序改為由下而上的合併排序，同鍵取左段即為穩定，不必再以原索引打破平手；標準庫的排序即使元素同為 `usize` 也要約 4 KB，合併排序約 1 KB。`sw-pal` 不得依賴 `sw-proto`，兩個 crate 各有一份（`sw_pal::ordered`、`sw_proto::sort`），連結器沒有把它們折疊。
2. **列數少的有序表改用排序的 `Vec`**（`924f6eec9`）：准入閘門的旗標與忙碌列、人類輸入閘門、session 事件決定與 profile 快照由 `BTreeMap`／`BTreeSet` 改為 `OrdMap`／`OrdSet`。鍵序、覆寫與移除語意由逐步對照測試固定；鎖的取得順序、持鎖範圍與通知時機沒有改動。插入與移除是 O(n)，只用在列數少的表。准入閘門的在途 ticket 表由全 daemon 共用、沒有總數上限，且多半依受理順序歸還，排序的 `Vec` 每次都要在鎖內搬移其後全部的列，因此維持 `BTreeMap`（`9f8f7269c`，與下述歷史淘汰的修正合計使 daemon 增加 9,200 B）。

daemon 內名稱含 `slice::sort` 的符號合計由 108,793 B 降為 62,844 B，名稱含 `BTreeMap` 或 `btree::` 的由 107,954 B 降為 79,692 B。YAML 的兩個非全序比較器、JSON 輸出的鍵排序（熱路徑）、第三方與 backtrace 的排序保留原樣。

*熱路徑*：逐一追過共用排序的呼叫端，RX 處理與 WAL 寫入路徑都沒有用到。隨命令執行的只有三處：

- `evict_history_locked`（命令受理與收尾）：歷史滿 512 筆後每次只多出一筆，改為走訪一次取最早完成者、同時間取先提交者，不再複製與排序全部候選（`a01250064`）。一次超出兩筆以上時才排序；這時的候選只會是剛結束的命令，或 session 沖刷整批終結後留下的紀錄，同一次沖刷的完成時間相同。
- 背景擷取登記（`capture.rs`，背景命令開始時）：擷取超過 64 筆才排序；依登記順序走訪、以登記時間為鍵，輸入近乎有序。
- regex 轉譯（`merge_ranges`）：編譯樣式時執行。profile 樣式只編譯一次；命令自帶 `--completion-regex` 與 self-test 的標記才會隨命令編譯。

其餘呼叫端是裝置、行程與環境掃描、規則與設定載入、列表回應、保管補收計時、停止與診斷。

淘汰一筆歷史的獨立微基準 `evict_one`（`opt-level = 2`、513 筆，執行 3 次、每次 15 輪，取最小值，單位 µs），「第 1 輪」是只換共用排序、尚未改成單次走訪的 `924f6eec9`：

| 完成順序相對於提交順序 | 起點 | 第 1 輪 | 現況 | 現況／起點 |
|---|---:|---:|---:|---:|
| 相同 | 17.03 | 16.92 | 5.51 | 0.32 |
| 近乎相同 | 33.56 | 22.27 | 5.52 | 0.16 |
| 亂序 | 35.68 | 34.79 | 5.58 | 0.16 |
| 大量同時間 | 35.21 | 34.79 | 5.78 | 0.16 |
| 相反 | 17.62 | 28.64 | 5.55 | 0.31 |

另一個微基準 `sorted_indices`（`opt-level = "z"`）只比較排序步驟：第三段的索引 quicksort 對本段的合併排序。64 筆（背景擷取的上限）已排序時新／舊為 0.81，512 筆為 0.79；亂序為 1.02 與 1.45，全反序為 6.15（255 → 1,570 ns）與 8.34（2,051 → 17,115 ns），前兩處的輸入都不是這兩種形狀。4～16 筆的小輸入每次最多多約 150 ns。本段才由標準庫排序改過來的呼叫端不適用這組數字，其中只有 regex 轉譯會隨命令執行，另外直接比較起點與 `924f6eec9` 的整個編譯（之後沒有再改這條路徑）：6 種樣式各 15 輪交錯，中位數比 0.99～1.01（每次編譯 59～1,119 µs）。以上是單機參考值，正式效能量測由編排者統一進行，本段不作效能通過判定。

**E2 第三段歷史（E10～E14；目前大小以上方第四段為準）**

| Linux 執行檔 | 本段起點 `e68189dcd` | 候選 `7fb5fedd9` | 減少 | 上限 | 餘裕 |
|---|---:|---:|---:|---:|---:|
| `serialwrapd` | 5,083,440 | 4,971,776 | 111,664 | 5,067,526 | 95,750 |
| `serialwrap` | 3,604,288 | 3,544,992 | 59,296 | 3,610,910 | 65,918 |

候選由正式命令 `scripts/rust/mkbundle.sh --release-bundle --stage 2 --profile release` 產生；表列是 bundle 執行檔的實際位元組數，包含 `.gnu_debuglink`。daemon 低於 E10 的 4,980,000 目標 8,224 bytes。`python3 -m scripts.rust.bench_v053 size-gate` 結果如下，上限未更動：

```text
serialwrapd：剝符號後 4,971,776 B，上限 5,067,526 B（0.98 倍上限），未超限
serialwrap：剝符號後 3,544,992 B，上限 3,610,910 B（0.98 倍上限），未超限
```

本段合併比較器為全序的排序實例：先對索引排序，以原索引打破同鍵平手，再以線性交換套用排列，保留穩定順序；比較次數 O(n log n)、套用 O(n)、額外空間 O(n)。環境、規則、裝置及服務屬性的有序表改逐筆 `insert`，重複鍵仍以後一筆值為準。daemon 的非 backtrace `stable::drift::sort` 實例由 44 組降為 16 組；第三方、YAML 非全序比較器及 JSON 熱路徑等保留既有實作。沒有變更最佳化等級、`perf` 字面過濾、panic 策略、輸出格式或診斷。

同一提交、同一建置路徑與參數強制重編後，兩支執行檔、兩份獨立除錯符號檔及 `SYMBOLS.json` 共五份產物逐位元組相同。候選執行檔 SHA-256：daemon `cd938de73245221bdc759faee6c035f0fb8b3b6e3f60032ca01d473c37fc085d`，CLI `b23dfe3ebe8ad7dcf6c8eb31e2dda98eb9eb4a0f1d88ae207676ea9b09094211`。這是相同環境與路徑的重建證據，未主張跨環境重建。

**E6 單次參考（E14）**

先保留第 1 輪的分支前後比較：本段起點 `e68189dcd` 對候選 `7fb5fedd9`，六個情境、每版各一個 worker，保留情境內取樣，所有 worker 均無錯誤。這組資料未涵蓋 160 條 regex 與長行遮罩，也未使用 E6 指定的 0.5.2 基準。狀態維持 **INSUFFICIENT**，不作正式效能通過判定：16 KB 命令與 console 回顯的單次比值高於 1.10，正式數字由編排者統一量測。第 7～13 節的舊基準與輪次不能替代本次參考值。

| 指標 | 單位 | 起點 | 候選 | 候選／起點 |
|---|---|---:|---:|---:|
| 命令額外延遲 | ms | 0.751561 | 0.667547 | 0.888214 |
| 命令總時間 p50 | ms | 56.920777 | 56.818082 | 0.998196 |
| 16 KB 命令 | CPU ms／命令 | 8.670019 | 10.233080 | 1.180283 |
| console 回顯 | ms | 0.711270 | 0.801305 | 1.126583 |
| 大輸出命令 | CPU ms／MB | 92.966953 | 93.487653 | 1.005601 |
| 全速 RX | CPU ms／MB | 52.569980 | 51.420337 | 0.978131 |
| 115200 RX | CPU ms／MB | 2545.256481 | 2573.552818 | 1.011117 |
| bootquiet RX | CPU ms／MB | 2696.910856 | 2720.463084 | 1.008733 |

第 2 輪補齊 E6 指定基準與情境（審查項 `V053-ab3fc06-1`）。下表的一般情境以 `bench-bins/v052` 的 0.5.2 正式執行檔為基準；115200／bootquiet 沿用上表本段起點的原始樣本，沒有重跑。候選仍是同一份 `7fb5fedd9` 正式 bundle，兩支執行檔雜湊與上列體積證據相同。新執行的六個情境、兩版共 12 個 worker 均無錯誤，每側各一次，未追加輪次。狀態仍為 **INSUFFICIENT**；console 回顯的單次比值高於 1.10，既有分支前後比較的超限值也全部保留。

| 指標 | 單位 | 基準 | 基準值 | 候選 | 候選／基準 |
|---|---|---|---:|---:|---:|
| 命令額外延遲 | ms | 0.5.2 | 0.650360 | 0.654689 | 1.006656 |
| 命令總時間 p50 | ms | 0.5.2 | 57.211207 | 56.752194 | 0.991977 |
| 16 KB 命令 | CPU ms／命令 | 0.5.2 | 7.100934 | 7.607225 | 1.071299 |
| console 回顯 | ms | 0.5.2 | 0.579817 | 0.682972 | 1.177910 |
| 全速 RX | CPU ms／MB | 0.5.2 | 54.797122 | 48.642583 | 0.887685 |
| 131,072 字元視窗（前景 4 MB 輸出） | CPU ms／MB | 0.5.2 | 88.099339 | 91.157226 | 1.034710 |
| 160 條 regex 規則 | CPU ms／MB | 0.5.2 | 12888.127538 | 12020.377174 | 0.932671 |
| 長行遮罩（64 KiB 一列，8 MiB 輸出） | CPU ms／MB | 0.5.2 | 83.878306 | 89.282903 | 1.064434 |
| 115200 RX | CPU ms／MB | `e68189dcd` | 2545.256481 | 2573.552818 | 1.011117 |
| bootquiet RX | CPU ms／MB | `e68189dcd` | 2696.910856 | 2720.463084 | 1.008733 |

補充入口為 `python3 -m scripts.rust.bench_v053.reference run --v052-bin "$V052_BIN" --candidate-bin "$CANDIDATE_BIN" --branch-bin "$BRANCH_BIN" --prior-raw "$PRIOR_RAW" --out "$E6_OUT"`，執行時依本項規則包進 heavy-slot。入口固定各列基準與情境，不呼叫正式 judge；缺樣本或 worker 錯誤保留在原始資料。0.5.2 兩支執行檔先依 `baselines.json` 核對 SHA-256；沿用的 RX 樣本則核對起點、候選雙方雜湊，結束後再檢查三組執行檔身分。0.5.2 SHA-256：daemon `aec89de8f9761565721e3e4479a340e99a01de8278a05b866bc1a214b2e7f798`、CLI `f10bce552272b64212b83b22f1d245e8f56e2754d56c17d05f891b44c9ce04c0`。

負載沿用先前 E6 的固定種子長行及規則組合。事件情境以 230400 baud 傳送 690,000 bytes，核對 160 條負載規則及一條 canary 全部載入、canary 恰完成一次、零丟行／失敗，CPU 包含 matcher 排空。長行情境逐位元組核對 WAL 全量，並依 Python 基線核對 131,072 字元視窗的 stdout 與 partial；一般視窗數字取自既有 `rx_full` 的 4 MB 大輸出指標，不另跑相同負載。命令延遲仍是 5 次暖機加 100 次取樣，沒有量到超過 512 筆命令後的歷史淘汰排序；本項僅以既有順序／複雜度測試約束該路徑，不宣稱已量得其效能。

原始證據檔為 `artifact-sizes.json`、`size-gate.log`、`stable-counts.json`、`repro-comparison.json` 與原分支比較的 `e6/raw.json`、`e6/summary.json`；第 2 輪補充為 `e6-complete/raw.json`、`e6-complete/summary.json`，包含三組執行檔身分、量測程式 SHA-256、沿用原始檔 SHA-256 與逐 worker 沙箱位置。完整產物位置列於本輪交付訊息。這次只改量測工具、回歸測試與文件，未改產品 Rust 碼，沿用上述正式體積與 5/5 重建證據。Windows workspace 已分別帶與不帶 `test-fakes` 交叉檢查通過，本段沒有建置 Windows release 或原生 bundle。

**E5、E9 歷史結果（由上述 E10 結果取代目前大小）**

| Linux 執行檔 | 分支起點 | 候選剝除後（`strip --strip-all`） | 上限 | 餘裕 |
|---|---:|---:|---:|---:|
| `serialwrapd` | 6,498,232 | 5,055,008 | 5,067,526 | 12,518（0.25%） |
| `serialwrap` | 3,800,816 | 3,600,704 | 3,610,910 | 10,206（0.28%） |

- 候選量自 `505ff92eb` 的 `mkbundle.sh --release-bundle --stage 2 --profile release`；相較起點分別減少 1,443,224、200,112 bytes。表列大小就是 bundle 內兩支執行檔的實際大小，已包含 `.gnu_debuglink`；size-gate 剝除複本後比較，不改 bundle。
- `size_limits.json` 的 `mode` 已由 `warn` 改為 `fail`；只改模式及說明，Linux／Windows 的上限與剝除命令都不變。daemon 距期望的 100 KB 餘裕尚差 87,482 bytes；依本輪收斂指示停止縮減。
- 本輪只做 Windows workspace 交叉檢查，沒有重建 Windows release 或原生 bundle。E4 歷史值為 daemon 5,798,400、CLI 3,410,944 bytes，不能作為目前 Windows 體積證據。
- 下列節區表與第 6 節保留 E4 歷史資料；新候選 section 及符號拆解見第 13 節。

**E4 歷史節區大小（剝除後的 daemon）**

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

## 6. E4 歷史：daemon 超過上限的缺口與可省的選項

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
| `sw-core` `2` → `s` | −694,376 | 視窗 1.141、長行 1.123（7 輪，順序沒有對調），超標 | **預定的下一項**：熱路徑（第 11 節）改寫後再調回並重量 |
| `sw-proto` `3` → `s` | −158,376 | 視窗 1.19～1.22、長行 1.17～1.23，超標 | 不採用，除非 `pycompat` 熱路徑改寫 |
| regex 搜尋相關 5 個 crate `s` → `z` | 約 −20,000 | 事件規則約 1.40，超標 | 不採用 |
| 全部 `z` | 到 4,769,504 | 相鄰變體視窗 1.199、事件規則 1.370、16 KB 命令 1.307 | 體積是唯一達標的配置，但 CPU 不過 |
| 拿掉 `perf` | 約 −378,000 | — | 依指示不動 |
| `panic = "abort"` | 約 −731,000（`.eh_frame` 480,744 + `.gcc_except_table` 195,992 + `.eh_frame_hdr` 54,532） | — | R7 禁止：op lane 靠 unwind 攔 panic |
| 程式碼層：巨型分派函式（`Service::dispatch` 127 KB、`run_inner` 101 KB、`handle_request_rest` 83 KB）、`crossbeam_channel`（197 KB）、`yaml_rust2`（81 KB） | 未量 | 無 | 屬功能／相依項目，不在這一項的範圍 |

即使 `sw-core` 與 `sw-proto` 都回到 `s`（連同 regex `s`、ICF、RELR 為 5,181,344），仍比上限多 113,818 位元組（2.2%），所以光靠調回 `sw-core` 的最佳化等級不夠，還需要程式碼層的瘦身（上表最後一列）。

## 7. R5 累計量測（對起點 `c2e16004`，每列 7 輪有效）

候選是出貨的建置：`61b1abf7` 的 release bundle（daemon `0b971326fbc7`、CLI `59680f4728bf`，剝除後的 SHA-256 前 12 位），起點 daemon 為 `1a24c2c6160e`。兩邊都在拋棄式沙箱（假板）跑，每輪各一次、先後順序逐輪對調（7 輪中起點先跑 4 輪、候選先跑 3 輪）、每列先各暖機一次；沒有作廢輪；實測期間 load 最高 11.09（作廢門檻 12）。

| 列 | 單位 | 有效輪 | 起點中位數 | 候選中位數 | 比值（中位數） | 最差配對 | 門檻 | 判定 |
|---|---|---:|---:|---:|---:|---:|---:|---|
| 131,072 字元視窗（前景 4 MB 輸出） | ms/MB | 7 | 114.78 | 125.68 | 1.095 | 1.297 | ≤ 1.10 | 通過 |
| 長行視窗（64 KiB 一列） | ms/MB | 7 | 109.88 | 115.14 | 1.048 | 1.135 | ≤ 1.10 | 通過 |
| 大量事件規則（160 條 regex） | ms/MB | 7 | 14,086.18 | 14,139.46 | 1.004 | 1.070 | ≤ 1.10 | 通過 |
| 16 KB 命令 | ms/命令 | 7 | 8.52 | 8.64 | 1.014 | 1.055 | ≤ 1.10 | 通過 |
| 持續 1 MB/s 接收 | ms/MB | 7 | 98.10 | 98.86 | 1.008 | 1.300 | ≤ 1.10 | 通過 |
| 全速 20 MB 接收（參考列） | ms/MB | 7 | 75.13 | 79.42 | 1.057 | 1.215 | ≤ 1.10 | 通過 |
| Unicode 最壞情況（lazy DFA 反覆清快取） | ms/MB | 7 | 7,386.16 | 7,380.50 | 0.999 | 1.136 | ≤ 1.10 | 通過 |
| 啟動就緒時間，0 session | ms | 7 | 12.94 | 12.95 | 1.001 | 2.028 | ≤ 1.05 | 通過 |
| 啟動就緒時間，8 session | ms | 7 | 499.93 | 495.83 | 0.992 | 1.058 | ≤ 1.05 | 通過 |
| 閒置 RSS，0 session | KB | 7 | 8,932.00 | 7,020.00 | 0.786 | 0.806 | ≤ 1.05 | 通過 |
| 閒置匿名記憶體，0 session | KB | 7 | 1,188.00 | 1,152.00 | 0.970 | 0.973 | ≤ 1.05 | 通過 |
| 閒置 RSS，8 session | KB | 7 | 18,696.00 | 17,116.00 | 0.915 | 0.934 | ≤ 1.05 | 通過 |
| 閒置匿名記憶體，8 session | KB | 7 | 10,052.00 | 10,132.00 | 1.008 | 1.044 | ≤ 1.05 | 通過 |

- 判定用中位數比值，13 列都在門檻內。**131,072 字元視窗的 1.095 很接近上限 1.10**，之後的改動要先看這一列。逐輪比值是 1.079、1.074、1.135、1.058、1.256、1.297、0.937。
- 「最差配對」是 7 輪之中候選÷起點最大的一輪，只作參考：量測時同機有其他工作，單輪值的離散較大；依第 3 節的規則不刪離群值，也不以單輪值判定。
- 閒置 RSS 較起點低是前面各項瘦身的結果（砍掉的程式碼不再被映射）。
- 原始樣本：`final2-cpu.jsonl`（證據目錄 `link-size/raw/`，每筆含 `order` 欄）。

**第一次量測不採用**：`final-cpu.jsonl`（7 輪，候選為未 remap 的 `16bb7989`）與 `final-remap-cpu.jsonl`（3 輪）的每一輪都是起點先跑、候選後跑。驅動程式先依輪次輪轉、奇數輪再反轉，只有兩個 side 時兩者互相抵銷，違反第 3 節第 1 點。那次的視窗列是 1.027，低估了代價；資料保留，不作為判定依據。第 4 節的逐項貢獻表是三個以上 side 的掃描，順序有變化，但只有 3～5 輪，僅供參考。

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

## 13. E5～E9 瘦身收尾（2026-12-27）

本節取代前文 E4 的現況結論；第 3～12 節保留為歷史量測。候選程式碼為 `505ff92eb`，分支起點為 `8d7a4225a`。本次重新開機後只量每項一次參考值；不把單次比較或原 judge 的 INVALID／INSUFFICIENT 記成正式 PASS，正式 E6 數字由編排者在安靜主機統一量測。

### 體積拆解

下列為 `nm -S --size-sort --demangle` 的符號大小分組；fat LTO 與 ICF 使跨 crate 歸屬有侷限，不能當成每個 crate 的獨立連結成本。兩支執行檔的前 60 個函式與前 40 個資料符號、完整 section 及符號表保存在證據的 `final-decomposition/`。

| 符號歸屬 | daemon 起點 | daemon 候選 | CLI 起點 | CLI 候選 |
|---|---:|---:|---:|---:|
| `sw_core` | 2,001,036 | 1,151,070 | 0 | 0 |
| `core` | 750,940 | 535,186 | 383,578 | 348,114 |
| `sw_daemon` | 323,653 | 278,529 | 0 | 0 |
| `std` | 322,976 | 301,607 | 157,660 | 157,036 |
| `sw_proto` | 308,083 | 177,384 | 292,698 | 170,450 |
| `sw_pal` | 229,093 | 226,970 | 220,305 | 220,305 |
| `alloc` | 200,460 | 183,208 | 98,698 | 95,946 |
| `crossbeam_channel` | 196,209 | 109,370 | 10,871 | 10,871 |
| `regex_automata` | 173,994 | 173,944 | 57,569 | 57,569 |
| `hashbrown` | 118,623 | 87,744 | 30,163 | 28,272 |
| `aho_corasick` | 108,198 | 108,139 | 0 | 0 |
| `regex_syntax` | 104,546 | 103,444 | 98,580 | 97,478 |
| `yaml_rust2` | 80,575 | 38,187 | 80,570 | 39,727 |
| `fancy_regex` | 59,164 | 59,014 | 62,081 | 61,246 |
| `indexmap` | 46,793 | 23,118 | 9,496 | 6,639 |
| `gimli` | 33,722 | 33,722 | 33,816 | 33,816 |

| section | daemon 起點 | daemon 候選 | CLI 起點 | CLI 候選 |
|---|---:|---:|---:|---:|
| `.text` | 5,154,517 | 3,669,749 | 2,519,925 | 2,308,117 |
| `.rodata` | 432,428 | 420,164 | 659,388 | 652,372 |
| `.data.rel.ro` | 95,352 | 103,144 | 74,376 | 76,360 |
| `.eh_frame` | 514,856 | 574,464 | 360,212 | 378,144 |
| `.gcc_except_table` | 216,420 | 193,060 | 125,640 | 123,116 |

daemon 函式前 60 名（bytes；同名符號依連結器的實際符號分列）：

| 順位 | 函式 | 起點 | 候選 |
|---|---|---:|---:|
| 1 | `sw_daemon::service::Service::dispatch` | 118,995 | 109,049 |
| 2 | `sw_daemon::daemon_main::run_inner` | 117,927 | 108,908 |
| 3 | `sw_core::session_core::SessionCore::dispatch_event` | 43,263 | 105,828 |
| 4 | `sw_core::session_core::SessionCore::handle_request_rest` | 68,927 | 52,539 |
| 5 | `<sw_core::session_manager::ManagerExec as sw_core::actor::EffectExecutor>::execute` | 28,394 | 30,508 |
| 6 | `sw_core::op_runner::run_command` | 41,459 | 24,819 |
| 7 | `std::sys::backtrace::__rust_begin_short_backtrace` | 11,416 | 24,260 |
| 8 | `sw_core::session_manager::Shared::create_session_locked` | 30,682 | 23,152 |
| 9 | `sw_core::session_manager::OpenCtx::open_bridge_with` | 未列入起點前 60 | 19,255 |
| 10 | `sw_core::session_manager::Shared::update_devices` | 39,082 | 19,184 |
| 11 | `regex_automata::meta::strategy::new` | 18,887 | 18,887 |
| 12 | `<std::backtrace_rs::symbolize::gimli::Cache>::with_global::<std::backtrace_rs::symbolize::gimli::resolve::{closure#1}>` | 18,171 | 18,171 |
| 13 | `sw_core::flash_endpoint::coordinator::FlashCoordinator::on_flash_open` | 21,888 | 18,104 |
| 14 | `std::panic::catch_unwind` | 未列入起點前 60 | 18,033 |
| 15 | `sw_core::session_manager::SessionManager::new_with_initial_devices` | 21,706 | 17,441 |
| 16 | `<sw_core::session_manager::ManagerExec as sw_core::actor::EffectExecutor>::execute_with_feedback` | 28,983 | 16,275 |
| 17 | `sw_core::session_manager::SessionManager::bind_with` | 21,554 | 16,114 |
| 18 | `std::sys::backtrace::__rust_begin_short_backtrace` | 11,416 | 14,806 |
| 19 | `sw_core::session_manager::Shared::bootstrap_sessions` | 24,875 | 14,694 |
| 20 | `sw_core::wal::WalWriter::append` | 13,086 | 14,541 |
| 21 | `sw_core::session_core::SessionCore::op_finished` | 11,604 | 14,251 |
| 22 | `sw_daemon::service::Service::handoff_stop` | 20,199 | 14,090 |
| 23 | `sw_proto::config_types::load_profiles` | 27,429 | 13,007 |
| 24 | `sw_core::actor::dispatch` | 20,268 | 12,544 |
| 25 | `sw_proto::pyre::parse::Parser::parse_sequence` | 9,410 | 12,510 |
| 26 | `<yaml_rust2::scanner::Scanner<T> as core::iter::traits::iterator::Iterator>::next` | 12,853 | 11,776 |
| 27 | `<std::backtrace_rs::symbolize::gimli::Context>::new` | 11,683 | 11,683 |
| 28 | `sw_core::session_core::SessionCore::start_next` | 18,093 | 11,170 |
| 29 | `serialwrapd::main` | 10,910 | 10,868 |
| 30 | `sw_core::session_core::SessionCore::begin_stop` | 17,474 | 10,684 |
| 31 | `regex_automata::nfa::thompson::compiler::Compiler::c` | 10,649 | 10,649 |
| 32 | `std::sys::backtrace::__rust_begin_short_backtrace` | 11,416 | 10,546 |
| 33 | `std::sys::backtrace::__rust_begin_short_backtrace` | 11,416 | 10,432 |
| 34 | `std::sys::backtrace::__rust_begin_short_backtrace` | 11,416 | 10,150 |
| 35 | `sw_core::session_manager::Shared::spawn_attach_mode` | 12,614 | 9,491 |
| 36 | `sw_core::session_manager::Shared::rematerialize` | 13,657 | 9,479 |
| 37 | `sw_core::session_manager::SessionManager::route_inner` | 17,691 | 9,324 |
| 38 | `sw_proto::yaml11::safe_load` | 未列入起點前 60 | 9,172 |
| 39 | `<sw_pal::process::NativeHandlerSpawner as sw_pal::process::HandlerSpawner>::run` | 未列入起點前 60 | 8,909 |
| 40 | `regex_automata::nfa::thompson::builder::Builder::build` | 未列入起點前 60 | 8,874 |
| 41 | `<gimli::read::dwarf::Unit<gimli::read::endian_slice::EndianSlice<gimli::endianity::LittleEndian>, usize>>::new` | 未列入起點前 60 | 8,765 |
| 42 | `fancy_regex::vm::run` | 未列入起點前 60 | 8,741 |
| 43 | `regex_automata::hybrid::search::find_fwd` | 未列入起點前 60 | 8,645 |
| 44 | `<std::sys::process::unix::common::Command>::spawn` | 未列入起點前 60 | 8,382 |
| 45 | `sw_core::command_completion::CompletionEvaluator::evaluate_snapshot_with_decision` | 11,633 | 8,276 |
| 46 | `regex_automata::nfa::thompson::pikevm::PikeVM::search_imp` | 未列入起點前 60 | 7,997 |
| 47 | `<regex_syntax::hir::translate::TranslatorI as regex_syntax::ast::visitor::Visitor>::visit_post` | 未列入起點前 60 | 7,960 |
| 48 | `sw_core::session_manager::drain_events` | 12,165 | 7,888 |
| 49 | `sw_proto::release_manifest::parse_manifest` | 未列入起點前 60 | 7,761 |
| 50 | `sw_core::profile_catalog::read_snapshot` | 未列入起點前 60 | 7,755 |
| 51 | `sw_core::arbiter::CommandRegistry::admit_with_line_limit` | 15,712 | 7,632 |
| 52 | `<core::cell::once::OnceCell<core::result::Result<addr2line::line::Lines, gimli::read::Error>>>::try_init::<<core::cell::once::OnceCell<core::result::Result<addr2line::line::Lines, gimli::read::Error>>>::get_or_init<<addr2line::line::LazyLines>::borrow<gimli::read::endian_slice::EndianSlice<gimli::endianity::LittleEndian>>::{closure#0}>::{closure#0}, !>` | 未列入起點前 60 | 7,624 |
| 53 | `sw_core::session_core::SessionCore::public` | 12,740 | 7,558 |
| 54 | `<sw_pal::process::posix::NativeProcessCtl as sw_pal::traits::ProcessCtl>::exec_or_wait` | 未列入起點前 60 | 7,553 |
| 55 | `sw_core::session_manager::SessionManager::list_sessions` | 12,522 | 7,526 |
| 56 | `core::ops::function::FnOnce::call_once{{vtable.shim}}` | 未列入起點前 60 | 7,402 |
| 57 | `miniz_oxide::inflate::core::decompress` | 未列入起點前 60 | 7,352 |
| 58 | `regex_automata::nfa::thompson::pikevm::PikeVM::which_overlapping_imp` | 未列入起點前 60 | 7,315 |
| 59 | `sw_core::session_core::SessionCore::answer_op` | 15,872 | 7,281 |
| 60 | `<sw_pal::proc_scan::posix::PosixProcScan as sw_pal::proc_scan::ProcScan>::uart_holders_same_uid` | 未列入起點前 60 | 7,266 |

資料表檢查：`.rodata` 由 daemon 432,428 降為 420,164 bytes、CLI 659,388 降為 652,372 bytes；本線沒有壓縮或移除 help、錯誤文字、profile 資產，也沒有調整相依 feature。主要縮減來自最佳化等級、集中字典／JSON 建構、共用字元陣列與控制字元搜尋路徑；回顯、事件比對與來源座標另省去不必要的配置。保留完整 Unicode 與終端控制字元分支。

可核對的中間證據：全 z 候選 daemon／CLI 為 5,098,696／3,599,560 bytes；共用字元切片後為 5,052,832／3,600,232；事件字元前綴借用後為 5,052,808／3,600,232；最後為 5,055,008／3,600,704。其他中間檔在重開機後缺失，不重建或補填推測數字。

### 單次 E6 參考值

| 項目 | 單位 | 0.5.2 正式版 | 候選 | 比值 | 參考值與上限比較 |
|---|---|---:|---:|---:|---|
| 命令總時間 | ms | 57.346494 | 56.976626 | 0.993550 | ≤ 1.1 |
| 大量事件規則（160） | ms/MB | 5143.617067 | 4834.231491 | 0.939851 | ≤ 1.1 |
| 長行遮罩 | ms/MB | 59.708900 | 53.049206 | 0.888464 | ≤ 1.1 |
| 131,072 字元視窗 | ms/命令 | 24.334912 | 22.341519 | 0.918085 | ≤ 1.1 |
| 16 KB 命令 | ms/命令 | 7.330761 | 8.323820 | 1.135465 | > 1.1 |
| 大輸出命令 | ms/MB | 95.580289 | 96.883237 | 1.013632 | ≤ 1.1 |
| console 回顯 | ms | 0.685055 | 0.801741 | 1.170331 | > 1.1 |
| 全速 RX | ms/MB | 60.052052 | 54.527152 | 0.907998 | ≤ 1.1 |
| 115200 接收 | ms/MB | 缺分支起點 | 2767.099951 | — | 證據不足（門檻 ≤ 1.05） |
| 開機靜默期 | ms/MB | 缺分支起點 | 2944.859285 | — | 證據不足（門檻 ≤ 1.05） |

### 證據與適用範圍

證據目錄由本輪交付訊息列出；核心檔案為 `build.log`、`e6-reference.py`、`e6-final/raw.json`、`e6-final/summary.json`、`final-decomposition/decomposition.json`、`size-gate.log`。原始資料記錄候選 commit、兩邊執行檔 SHA-256、量測腳本 SHA-256 與每筆 worker 路徑。舊文字證據沿用已還原的原路徑，遺失者視為沒有。

本輪沒有再改效能程式碼。單次參考值超限及兩項缺基準均交由編排者處理；可行做法為：（一）使用可驗證的分支起點 bundle，在安靜主機完成正式比較，再決定採用；（二）若正式量測仍超標，另開後續項恢復符合 CPU 門檻的配置並重新評估體積。兩者都不放寬 E6。

E8 本輪的可重現範圍是同一路徑、同一指定 target 的強制重編譯；沒有啟動會建立其他 checkout／target 的跨路徑腳本。對外輸出由 sw-proto 的 JSON／文字 golden、sw-core 與 sw-daemon／sw-cli 整包測試守門；因起點 bundle 遺失，本輪沒有新增完整起點與候選的 CLI/help／WAL 位元組對照證據，既有斷言全部保留。
