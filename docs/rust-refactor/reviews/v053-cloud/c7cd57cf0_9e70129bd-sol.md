> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-c7cd57c-1 | High | 已修 `9e70129bd` | 0 | `41e53ef67` 的兩個封鎖 SIGINT 案例在修正前均因預期 `130`、實得 `-2` 而失敗。候選在 Linux／CPython 3.12.3 實跑四種組合，版本與 PyYAML 分別中斷時，封鎖回 `130`、未封鎖回 `-2`，另一項仍成功。[修正前紅燈](/tmp/sw.JjqoM8/red.log:30) · [回歸測試](tests/test_rust_doctor_probe.py:66) |

## B 新發現

| 審查項目 | 結果 |
|---|---|
| YD1　失敗時的 `ok`、`detail`、`fix` | **未通過。** 既有失敗表與新增的四種中斷組合均通過。但 POSIX runtime 無法匯入 `signal` 時，中斷處理本身會拋出第二個例外，使 PyYAML 的 `detail` 和 `fix` 都改變。 |
| YD2　並行順序、逾時、恐慌 | 固定輸出順序、雙向逾時，以及 runtime／minicom 恐慌隔離均通過。下列新案例仍保留已完成的版本結果，但中斷的 PyYAML worker 未通知主執行緒，導致 doctor 等滿五秒。與 YD1 共列一項。 |
| YD4　setup／start 驗證 | **通過本輪增量審查。** 逐一核對 `41e53ef67`、`9e70129bd`，區間內無 merge commit。唯一產品碼變更在 doctor 探測腳本；setup 安裝驗證、fsync、復原及 daemon start 行程身分核對均無差異。[既有成本與驗證紀錄](docs/startup-performance.md:144) |

**V053-9e70129-1 [High]**　[doctor_probe.py:48](crates/sw-cli/src/doctor_probe.py:48) — 新增的 `import signal` 位於 `KeyboardInterrupt` 處理區內。若 runtime 無法匯入這個標準庫模組，worker 會以 `ModuleNotFoundError` 退出，跳過結果發布與 `done.release()`。

以未封鎖 SIGINT 的 CPython 3.12.3，沿用本輪測試的 PyYAML `__getattr__` 中斷注入，再以 `sys.modules['signal']=None` 模擬模組不可匯入，得到以下結果。這是故障注入實測，沒有更動主機的 Python 安裝。

| 執行對象 | 實際結果 |
|---|---|
| 原有獨立 PyYAML 探測 | 子程序退出碼 `-2`。 |
| 增量起點 `c7cd57cf0` | 合併程序正常退出，PyYAML 列為 `[-2,"",""]`。 |
| 候選 `9e70129bd` | 五秒逾時，最後快照為 `[[0,"3.12.3\n",""],null]`，stderr 為 `ModuleNotFoundError`。 |

依正式 Rust 轉換路徑，PyYAML 的 `ok` 仍為 `false`，但 `detail` 從 `未安裝` 變成 `無法執行 daemon Python runtime（逾時（5 s））`，`fix` 從安裝 PyYAML 變成重新安裝發佈組合。[逾時快照轉換](crates/sw-cli/src/doctor_cmd.rs:1014) · [診斷三欄斷言](crates/sw-cli/tests/doctor_c8_tail.rs:145)

**確切修法。** POSIX 分支直接使用 CPython 內建的 `_signal.pthread_sigmask(_signal.SIG_BLOCK, [])` 與 `_signal.SIGINT`。已確認本機出貨對應的 CPython 3.12.3 提供這三個成員。將 `signal` 不可匯入的條件加入既有兩種遮罩案例，斷言程序正常退出、兩列均已發布，且退出碼與獨立直譯器相同。

**定向測試命令與最後一行。** 兩組依序執行。Rust 三個目標分別通過 4、4、60 例。

```bash
export CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-startup-target
export PYTHONDONTWRITEBYTECODE=1
slot=~/b-log/rust-refactor/exec/v053/bin/light-slot

"$slot" python3 -m pytest -q -p no:cacheprovider tests/test_rust_doctor_probe.py
# 23 passed in 11.15s

"$slot" cargo test --locked -p sw-cli --features test-fakes \
  --test doctor_c8_tail --test mgmt_doctor --test cov_doctor_cmd
# test result: ok. 60 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.08s
```

兩個指定模型的 pi API 本次均回覆額度不足。已核對工作線實際啟動的審查程序為 Codex 訂閱入口 `gpt-6.2-astra`。審查結束時工作樹乾淨。

## 既有碼待辦（不計入結論）

既有 workspace 紀錄仍有四項失敗。兩項 handoff 測試在起點也有失敗紀錄；`daemon_starts_ttymcu_after_bootstrap` 與 `daemon_ttymcu_path_env_override` 的整包逾時原因仍未釐清。本輪未重跑 workspace。[整包紀錄](/tmp/sw.JjqoM8/workspace-complete.log) · [handoff 起點紀錄](/tmp/sw.JjqoM8/baseline-handoff.log) · [MCU 起點核對](/tmp/sw.JjqoM8/baseline-mcu-confirm-summary.log)

## 對裁決的異議（不計入結論）

無。

結論：需修正