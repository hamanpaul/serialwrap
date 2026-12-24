# 發布執行檔的建置設定與量測（0.5.3 E4）

對應 0.5.3 裁決「執行檔瘦身」R3、R5～R9。本文先寫死量測規則，結果與取捨寫在後面各節。

## 建置設定（R7）

| 項目 | 設定 | 位置 |
|---|---|---|
| LTO | `lto = "fat"` | `Cargo.toml` `[profile.release]` |
| 編譯單元 | `codegen-units = 1`（起點就已是 1，這一項沒有增量） | 同上 |
| 最佳化等級 | 預設 `opt-level = "z"`；`sw-proto`、`sw-core` 用 `"s"` | `[profile.release]`、`[profile.release.package.*]` |
| `panic` | **維持 `unwind`**（op lane 靠 unwind 攔 panic）；整個 repo 不得出現 `panic = "abort"` | 守門：`tests/test_release_link_profile.py` |
| ICF | `-Wl,--icf=all` | `crates/sw-daemon/build.rs`、`crates/sw-cli/build.rs` |
| RELR | `-Wl,-z,pack-relative-relocs` | 同上 |

連結器：rustc 1.96 在 x86_64 Linux 預設用隨工具鏈附的 `rust-lld`（`.comment` 為 `Linker: LLD`），所以本機與 hosted runner（`dtolnay/rust-toolchain@1.96.1`）用的是同一個連結器，ICF 與 RELR 不依賴系統的 `ld`。
旗標放在 `build.rs` 而不是 `.cargo/config.toml`：`RUSTFLAGS` 環境變數會整個蓋掉設定檔的 `rustflags`（覆蓋率流程就會設），`build.rs` 的 `cargo:rustc-link-arg-bins` 不受影響，也只作用在 Linux、release 剖面、bin 目標（測試執行檔與 debug 建置不吃）。

## 量測規則（事先寫定，量測開始前提交）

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

- 同一 commit 用 `git archive` 展開到兩個不同的目錄，各用獨立的 `CARGO_TARGET_DIR`、同一個 `CARGO_HOME` 各建一次：剝除後的執行檔、符號檔與 `SYMBOLS.json` 的 SHA-256 必須全部相同（`scripts/rust/check_reproducible_build.sh`）。
- 範圍：同一台機器、同一個 `CARGO_HOME`。registry 相依的原始碼路徑（panic 位置字串）含 `CARGO_HOME`，跨機器的可重現不在這一項的範圍。
- 除錯符號檔以 GNU build-id 配對，用 `addr2line` 解出行號驗證。

### CI 建置時間（推估）

不在 hosted runner 實跑。以本機「乾淨 release 建置的牆鐘時間」候選 ÷ 起點的比例，乘上各 CI job 目前的建置時間，標明為**推估**。
