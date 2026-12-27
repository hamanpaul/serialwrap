> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

| 審查項目 | 結果 |
|---|---|
| YD1　失敗時的 `ok`、`detail`、`fix` | **未通過。** 版本不足、runtime 無法定位或啟動、匯入失敗、`SystemExit` 溢位及一般訊號遮罩下的 `KeyboardInterrupt` 均通過定向測試。封鎖 SIGINT 時，候選改變了 `python.detail` 的退出碼，見下列 finding。 |
| YD2　並行順序、逾時、恐慌 | **通過。** 屏障測試確認 runtime 尚未放行時，其他檢查已能完成，最終輸出仍依固定順序排列。雙向逾時測試保留另一項已完成的結果，runtime 與 minicom 的恐慌注入測試也保留其餘檢查。 |
| YD4　setup／start 驗證 | **通過本輪增量審查。** 四個 commit 均未改動 setup 或 daemon start 的產品路徑。兩者的前五大成本可對回原始 trace，66 次 `fsync` 是起點計數。候選與起點的 daemon 二進位 SHA-256 相同。 |

**V053-c7cd57c-1 [High]** [doctor_probe.py:45](crates/sw-cli/src/doctor_probe.py:45) — `ee1c1e77f` 將 POSIX 的 `KeyboardInterrupt` 一律映射為 `-2`。在 Linux／CPython 3.12.3，父程序封鎖 SIGINT，再執行既有的版本查詢中斷案例，獨立直譯器退出碼為 `130`，合併探測回報 `-2`。因此 `python.detail` 預期為 `無法執行 daemon Python runtime（rc=130）`，實際為 `無法執行 daemon Python runtime（rc=-2）`。`ok=false`、`fix` 與 PyYAML 結果均相同。該行在 `651f8bfa7` 對此案例回報 `130`，差異由本輪引入。[Rust 診斷轉換](crates/sw-cli/src/doctor_cmd.rs:951)

修法是在 POSIX 的 `KeyboardInterrupt` 分支讀取繼承的訊號遮罩，例如使用 `signal.pthread_sigmask(signal.SIG_BLOCK, [])`。SIGINT 被封鎖時回 `130`，可送達時回 `-2`。將既有測試參數化，在子程序分別使用兩種遮罩，兩者都以獨立直譯器的實際退出碼為預期值。[既有失敗斷言](tests/test_rust_doctor_probe.py:69)

**實際測試命令與最後一行。** 以下 `light-slot` 解析至 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。

```bash
CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-startup-target PYTHONDONTWRITEBYTECODE=1 \
  light-slot python3 -m pytest -q -p no:cacheprovider tests/test_rust_doctor_probe.py
# 20 passed in 11.03s

CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-startup-target \
  light-slot cargo test --locked -p sw-cli --features test-fakes \
  --test doctor_c8_tail --test mgmt_doctor --test cov_doctor_cmd
# test result: ok. 60 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.07s

PYTHONDONTWRITEBYTECODE=1 python3 -c \
  'import os, signal, sys; signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGINT}); os.execvp(sys.argv[1], sys.argv[1:])' \
  ~/b-log/rust-refactor/exec/v053/bin/light-slot \
  python3 -m pytest -q -p no:cacheprovider \
  tests/test_rust_doctor_probe.py::test_probe_keyboard_interrupt_matches_legacy
# 1 failed in 0.23s
```

Rust 三個測試目標分別通過 4、4、60 例。已逐筆核對 `651f8bfa7..c7cd57cf0` 的四個 commit，無 merge commit。既存 stage 2 證據可追至起點 `3e11d8e49` 與候選 `1ef982ab4`，兩份 doctor stdout 均為 2,632 bytes 且內容相同，stderr 皆空。單輪效能結果維持「證據不足」。兩個指定模型的 pi API 均回覆額度不足，本次由工作線的 Codex `gpt-6.2-astra` 備援入口完成審查。工作樹乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正