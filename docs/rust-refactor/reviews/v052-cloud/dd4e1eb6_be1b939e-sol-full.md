> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。

## B 新發現

**V052-be1b939-1 [High] [session_core.rs:7107](crates/sw-core/src/session_core.rs:7107) — busy reprobe 未檢查 human 半行閘門，可能替使用者送出未完成的命令。**

- **反例**：session 為 `ATTACHED / READY_PROMPT_TIMEOUT`；human console 輸入 `echo unfinished`，尚未按 Enter；每 50 ms 持續收到 log，human 停止輸入超過 60 秒。
- **預期／實際**：半行仍在途，應保持零登入 TX；實測半行仍開啟，卻產生 **1 個 `StartLogin`**。現行判斷只看 60 秒的 `human_active`，沒有檢查 `human_line_in_flight(now)`。正式登入入口隨即送空行（[login_fsm.rs:721](crates/sw-core/src/login_fsm.rs:721)），會提交 human 尚未確認的半行。
- **本包歸屬**：相同的持續 log 輸入在 base 會被 RX 靜默閘擋住；`1dad3c92` 新增的 busy 路徑讓此情境開始送出 probe。
- **修法**：busy 重探規劃及送出前，檢查共用的 human 行／半行狀態；被擋下時不得消耗 `N_busy`。補上 human 活躍視窗過期後、半行仍存在的定向回歸。

**V052-be1b939-2 [Medium] [login_wait.rs:204](crates/sw-core/src/login_wait.rs:204) — 未經裁決的 256 字元上限，使合法長 prompt 無法通過 R361-2。**

- **反例**：使用出貨 `op3-template`，prompt 為 `root@opi:/`＋260 個 `a`＋`# `。初次 probe 回乾淨 prompt；預設 READY probe 回：
  ```text
  echo __READY__deadbeef
  __READY__deadbeef
  <上述 prompt>LOG
  ```
  三行同次發布，沒有 human TX。
- **預期／實際**：符合 R361-2 的全部條件，應為 `Ready`；實測為 `NotReady("READY_PROMPT_TIMEOUT")`。迴圈只檢查前 256 字元，永遠看不到末尾的 `# `。
- **修法**：移除這個額外的語意截斷，讓已保留 RX 視窗中的完整合法 prompt 都能參與判定；補上長 prompt 搭配同行 log 的回歸測試。

**核對與實跑**

已核對 `dd4e1eb6..be1b939e` 全部 17 檔及六筆 commit。A～E 對應列未見刪除或削弱斷言；B9／B10、C9、D 組依裁決保留預期。本包沒有 Python 測試變更，也未修改 golden。工作樹保持乾淨。

以下各 Cargo 命令均使用此共同前綴，依序執行：

```bash
CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v052-361-login-under-log-target CARGO_BUILD_JOBS=6 CARGO_INCREMENTAL=0 nice -n 10
```

```bash
cargo test -p sw-core --features test-fakes --test i361_login_prompt_under_log --test reprobe --test session_core_reprobe_p7 --test session_core -- --test-threads=1
cargo test -p sw-daemon --features test-fakes --test i361_busy_reprobe_e2e --test login_retention_rpc --test issue311_secret_echo -- --test-threads=1
cargo test -p sw-core --features test-fakes --test login_fsm_full -- --test-threads=1
cargo test -p sw-core --features test-fakes --lib login_wait::tests -- --test-threads=1
```

各測試最後結果行如下：

| 測試 | 最後結果行 |
|---|---|
| i361_login_prompt_under_log | `test result: ok. 39 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.76s` |
| reprobe | `test result: ok. 18 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.43s` |
| session_core_reprobe_p7 | `test result: ok. 22 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.60s` |
| session_core | `test result: ok. 90 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.24s` |
| i361_busy_reprobe_e2e | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.09s` |
| login_retention_rpc | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.31s` |
| issue311_secret_echo | `test result: ok. 61 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 44.54s` |
| login_fsm_full | `test result: ok. 37 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.58s` |
| login_wait::tests | `test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 82 filtered out; finished in 0.05s` |

最初兩次將 daemon 測試誤列至 `sw-core`，Cargo 回報 `no test target named`，未執行測試；已更正套件並完成上述實跑。

自行構造的測試原始碼經 stdin 編譯，沒有新增或修改原始碼檔；執行命令：

```bash
nice -n 10 ~/.cache/serialwrap-cargo/solrev-v052-361-login-under-log-target/review_i361 --test-threads=1 --nocapture
```

最後結果：`test result: FAILED. 2 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.08s`

兩個失敗即上述 findings；另兩例確認重探途中 release／裝置移除後，遲到的成功結果不會把 session 改成 READY。證據來自 FakeClock／CoreHarness／LoginRig，未觸及實體 UART 或 production daemon；大量小批 RX 的效能未另做壓測。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正