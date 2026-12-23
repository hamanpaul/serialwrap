> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-7d36fec-1 | Medium | 已修 `52b18303` | 0 | [release_symbols.py:286](scripts/rust/release_symbols.py:286) 要求平台格式相符，Windows 另核對 debuglink 檔名與 CRC32；驗證移至執行與打包之前。「錯配後重新產生 manifest」等拒收案例實跑通過。 |
| V053-7d36fec-2 | Medium | 已修 `747bdaae` | 0 | [win-runner.sh:167](scripts/rust/win-runner.sh:167) 搬移掃描來源與 TSV；[unicode_name_tests.rs:16](crates/sw-proto/src/pyre/unicode_name_tests.rs:16) 優先採用執行期資料根。兩項 staging 測試通過；另實測不存在的資料根會失敗，沒有偷偷退回來源樹。 |

## B 新發現

| 審查清單 | 結果 |
|---|---|
| S1 逐筆等價、拒收、誤認機率 | 143,514 筆名稱對照、大小寫／空白變體、無效名稱、表內鍵唯一性測試通過。`35,296 / 2^44 ≈ 2.006×10⁻⁹` 成立，前提仍是均勻雜湊模型；測試不證明該前提本身。 |
| S2 Unicode 類別與輸入路徑 | 掃描測試及既有 corpus／golden 通過。核對 profile、event matcher、completion 路徑均經 `pyre`；另構造四組非 ASCII 輸入，結果與 Python 一致。本輪產品 regex 程式未變，未另建修改前執行檔做直接 A/B。 |
| S3 發布與符號配對 | 靜態核對 tag、RC、promote、Windows 補傳仍接上符號資產與共用驗證器；相關配對及發布守門測試通過。未取得本輪原生 Windows 執行證據；本機完整建包受唯讀限制阻擋，詳見下方。 |
| S4 unwind | release 的 `panic`、`opt-level`、LTO 均未改動。 |

逐一審閱 `3d0e1cfa`、`52b18303`、`747bdaae`，沒有 merge commit。範圍限於 `7d36fecd..747bdaae`；結束時 HEAD 為 `747bdaae46c9b9b25810dd151ebd3826039c5e08`，工作樹乾淨。

**NO FINDINGS**

**實跑驗證**

以下整組驗收均經 `heavy-slot serialwrap-v053 nice -n 10` 串行執行，checkout 唯讀掛載；使用指定 `CARGO_TARGET_DIR`、`CARGO_BUILD_JOBS=6`、`CARGO_INCREMENTAL=0`、`RUST_TEST_THREADS=1`。各紀錄開頭包含 HEAD、工作樹狀態與完整命令。

| 實際命令／紀錄 | 結果與最後非空行 |
|---|---|
| `python3 -B -m pytest -q -p no:cacheprovider tests/test_release_symbols.py tests/test_rust_win_runner_data_staging.py tests/test_rust_hosted_checkout.py`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-r2-pytest.log) | rc=0；**`58 passed in 1.86s`**。涵蓋本輪修改的測試檔與共用 fake helper。 |
| `cargo test --locked -p sw-proto`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-r2-proto.log) | 合計 **196 passed**；最後為 doc-test：`test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s` |
| `cargo test --locked -p sw-cli --all-features`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-r2-cli.log) | 合計 **895 passed、4 ignored**；最後為 doc-test：`test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s` |
| `cargo test --locked -p sw-core --features test-fakes --lib`，另指定 17 個相關 `--test`，完整命令見[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-r2-core.log) | 合計 **1039 passed**；最後：`test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.60s` |
| `cargo test --locked -p sw-daemon --all-features --test dispatch`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-r2-dispatch.log) | `test result: ok. 242 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 285.58s` |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-r2-windows.log) | rc=0；`Finished dev profile [unoptimized + debuginfo] target(s) in 0.05s` |
| `python3 -B -m policy_check --repo .`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-r2-policy.log) | rc=0，0 fail、2 warn（R-19、R-22）；最後：`133 code(s) across 2 namespace(s) documented.` |
| `python3 -B -m tools.contracts check`：[紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-r2-contracts.log) | rc=0；最後一行 JSON 包含 `"findings":[],"ok":true`，完整行見紀錄。 |

非 ASCII 自建小型測試與 Python 對照：

| Pattern／輸入 | Rust／Python 結果 |
|---|---|
| `(?i)[σ]+`／`x ςΣ` | `(2, 4)` |
| `\b\w+\b`／`。漢é！` | `(1, 3)` |
| `\d+\s\w+`／`x٣٤\u2003字` | `(1, 5)` |
| `(?a)\d+`／`٣4` | `(1, 2)` |

另以 `SW_TEST_DATA_DIR=/nonexistent` 執行 `--exact pyre::unicode_name_tests::every_tsv_name_resolves_to_its_codepoint --nocapture`，得到預期的 **0 passed、1 failed**，明確指出缺少該資料根下的 TSV。[完整命令與紀錄](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-r2-extra.log)

**驗收限制**

驗收第 5 項實際嘗試：

```bash
bash scripts/rust/mkbundle.sh --release-bundle --stage 2 --profile release \
  --out "$CARGO_TARGET_DIR/review-r2-bundle" \
  --symbols-out "$CARGO_TARGET_DIR/review-r2-symbols"
```

rc=1；[紀錄最後一行](~/.cache/serialwrap-cargo/solrev-v053-v053-binary-size-target/review-r2-bundle.log)為：

```text
scripts/rust/mkbundle.sh: line 378: …/crates/sw-cli/src/embedded_code_fingerprint.bin: Read-only file system
```

因此包內 SHA256SUMS、隔離 `--version`／`doctor`、addr2line **未完成本輪驗收**。未改為可寫 checkout。

`tests/test_release_workflow.py` 同時被 brief 要求與明文禁止執行，本輪遵守禁止條款，未執行。首次兩次 pytest 啟動另遇 bwrap 掛載點與 `/dev/null` 問題，均在案例收集前失敗；修正隔離參數後取得上述 58 passed。

本結論僅判定兩項前輪 finding 與本輪增量缺陷，不代表完整發布驗收通過。

## 既有碼待辦（不計入結論）

無新增。

## 對裁決的異議（不計入結論）

無。

結論：可放行