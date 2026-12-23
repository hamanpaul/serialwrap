> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。

## B 新發現

審查範圍為 `a958e991..7d36fecd` 的六個提交，無 merge commit。結束時 HEAD 為 `7d36fecd573212c50ad8dfb024793bcb0b7f0923`，工作樹乾淨。

| 審查清單 | 結果 |
|---|---|
| S1 逐筆等價、拒收、誤認機率 | 名稱逐筆對照、大小寫／空白變體、無效名稱與表內鍵唯一性測試通過。`35,296 / 2^44 ≈ 2.006×10⁻⁹` 的計算成立；這是均勻雜湊模型下的界限，測試沒有證明均勻性本身。 |
| S2 Unicode 類別與輸入路徑 | 未找到未經展開的正式呼叫路徑；profile、event、completion 均經 `pyre`。既有 corpus／golden 未變且測試通過；另構造四組非 ASCII 輸入，Rust 與 Python 結果一致。未另建修改前 Rust 執行檔做直接 A/B。Windows 測試搬移有缺陷，見第 2 項。 |
| S3 發布、符號、安裝更新 | 靜態確認 tag、RC、promote、Windows 補傳均列入符號資產，安裝仍選精確檔名。但預編路徑可接受錯誤配對，見第 1 項。未取得原生 Windows 或本輪完整 bundle 驗收證據。 |
| S4 unwind | `[profile.release]` 的 `panic = "unwind"`、最佳化與 LTO 設定均未改動。 |

非 ASCII 定向比較結果：

| Pattern／輸入 | Python 與本輪 Rust |
|---|---|
| `\d+\b`／`a ٣٤ ` | `(2, 4)` |
| `(?i)[à-ä]+`／`x Â` | `(2, 3)` |
| `\w+\s\w+`／`é　字` | `(0, 3)` |
| `(?a)\w`／`é` | 不匹配 |

**實跑驗證**

Cargo 使用指定的 `CARGO_TARGET_DIR`、`CARGO_BUILD_JOBS=6`、`CARGO_INCREMENTAL=0`、`RUST_TEST_THREADS=1`；重負載命令均包在 `heavy-slot serialwrap-v053 nice -n 10`，依序執行。

| 命令／完整紀錄 | 結果及最後非空行 |
|---|---|
| `cargo test --locked -p sw-proto` | rc=0；最後為 doc-test：`test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`。S1 lib、名稱表與 S2 測試均通過。 |
| `cargo test --locked -p sw-cli --all-features`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-8.log) | 合計 **895 passed、4 ignored**；最後為 doc-test：`test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`。 |
| `cargo test --locked -p sw-core --features test-fakes`，完整 `--lib`／`--test` 清單見[第一組](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-2.log)、[補測組](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-10.log) | 合計 **1089 passed**。兩組最後分別為 `13 passed; 0 failed`（0.34s）及 `17 passed; 0 failed`（3.85s）。 |
| `cargo test --locked -p sw-daemon --all-features --test dispatch`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-3.log) | `test result: ok. 242 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 288.13s` |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-4.log) | rc=0；`Finished dev profile [unoptimized + debuginfo] target(s) in 9.42s` |
| `python3 -B -m pytest -q -p no:cacheprovider tests/test_release_symbols.py tests/test_release_rc_workflow.py tests/test_stage3_blackbox_frozen_deps.py tests/test_rust_hosted_checkout.py`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-5.log) | **`120 passed in 205.13s (0:03:25)`** |
| `python3 -B -m policy_check --repo .`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-6.log) | rc=0，0 fail、2 warn；最後為 `133 code(s) across 2 namespace(s) documented.` |
| `python3 -B -m tools.contracts check`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-7.log) | rc=0；最後一行 JSON 為 `"findings":[],"ok":true`，完整內容見紀錄。 |

CLI 初跑因我將 TMPDIR 放在真實 HOME 之下，觸發兩項隔離斷言；改用 brief 指定的 `/tmp/sw.*` 後，全套重驗通過。初次失敗保留在 [review-1.log](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-1.log)。

驗收 5 實際嘗試以 `bwrap` 唯讀掛載工作樹，再執行：

```bash
bash scripts/rust/mkbundle.sh --release-bundle --stage 2 --profile release \
  --out "$CARGO_TARGET_DIR/review-bundle" \
  --symbols-out "$CARGO_TARGET_DIR/review-bundle-debug"
```

rc=1；最後一行為：

```text
scripts/rust/mkbundle.sh: line 378: …/crates/sw-cli/src/embedded_code_fingerprint.bin: Read-only file system
```

完整隔離命令與錯誤見 [review-11.log](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-11.log)。因此內層 SHA256SUMS、隔離 `--version`／`doctor`、addr2line **未完成本輪驗收**。`tests/test_release_workflow.py` 因 brief「禁止」節明列不得執行而未跑；這與驗收 4 衝突，不能宣稱所有修改的 Python 測試均已實跑。

**V053-7d36fec-1 [Medium]** — [scripts/rust/mkbundle-windows.ps1:379](scripts/rust/mkbundle-windows.ps1:379)：預編路徑重新製作 manifest，會接受錯誤符號配對。

- **情境：** `-PrebuiltBinDir` 提供建置 A 的已剝除執行檔，以及建置 B 的同名 `.debug`。腳本複製兩者後重新計算各自 SHA-256，產生新的 `SYMBOLS.json`；驗證只確認檔案符合這份新紀錄，沒有確認兩者來自同次建置。
- **實測：** 以既有 ELF／PE 測試替身呼叫正式 `write_manifest` → `verify_dir`，錯誤建置 PE 與跨平台 ELF 符號皆得到 `ACCEPTED`。[release_symbols.py:255](scripts/rust/release_symbols.py:255) 也沒有要求 Windows 符號必須為 PE。
- **預期／實際：** 應拒絕錯配；實際可產出通過驗證、卻無法正確除錯的符號資產。
- **修法：** 預編輸入須攜帶拆符號當下產生的原始 manifest，先驗證並沿用該配對，不重新認證任意兩檔；另檢查 Windows binary／debug 均為 PE。補上「錯配後重新產生 manifest」的回歸案例。

**V053-7d36fec-2 [Medium]** — [crates/sw-proto/tests/regex_no_unicode_classes.rs:162](crates/sw-proto/tests/regex_no_unicode_classes.rs:162)：新增測試所需來源未接上 Windows staging，交叉執行會失敗。

- **情境：** 現行 [win-runner.sh:140](scripts/rust/win-runner.sh:140) 的搬移清單沒有 `sw-proto` 原始碼與相關掃描來源；新測試卻在 `SW_TEST_DATA_DIR/crates` 掃描它們。
- **實測：** 將 `SW_TEST_DATA_DIR` 指向缺少這些來源的測試資料目錄，執行 `--exact direct_regex_patterns_avoid_unicode_classes --nocapture`，得到 **`0 passed; 1 failed`**，錯誤為「掃描器未找到 yaml11 resolver 的字面樣式（只找到 0 處）」。這是 Linux 上的 staging 條件重現，未執行 Windows interop。
- 此外，[unicode_name_tests.rs:14](crates/sw-proto/src/pyre/unicode_name_tests.rs:14) 仍以編譯期 `CARGO_MANIFEST_DIR` 讀 TSV，交叉建置後會保留 Linux 路徑，無法使用 Windows 搬移資料。
- **修法：** runner 搬移完整掃描來源與 TSV；lib 測試改從執行期資料根讀取 TSV，保留目前缺資料即失敗的斷言。不能只補 L1 登記或略過測試。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正