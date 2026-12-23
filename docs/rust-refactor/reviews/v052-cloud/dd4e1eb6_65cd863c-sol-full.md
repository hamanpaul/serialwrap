> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。

## B 新發現

**V052-65cd863-1 [Medium] [uart_bridge.rs:150](crates/sw-core/src/uart_bridge.rs:150) — 積壓超過四批且最新快照停在半行時，漏記第一個 t_c，使原應完成的命令逾時。**

`probe_candidate()` 先推進 `probed_end`，但在 `latest=false` 且批數超過四批時完全略過回溯。先前已發布的合格候選因此永久漏查；下一批重新符合分類時，才錯誤起算 C。問題由 `fbdd9b30` 引入。

**實跑反例**（時刻相對命令 TX）：

- 115200、Q=55,555,555 ns、C=500 ms、命令期限 504 ms。
- 等待者停在 1 ms 的 echo 批；2 ms 發布 `X\r\nroot@t:/# `。
- 3、4、5、6 ms 各發布一批 `x`，才放行等待者：共五批積壓，最新快照是半行。
- 7 ms 補換行，後續每 45 ms 發布完整 log，持續重置 Q。
- **預期**：t_c=2 ms，502 ms 回 `done`。
- **實際**：502 ms 仍等待，504 ms 回 `error / PROMPT_TIMEOUT`。對照組只積壓四批時，502 ms 正常回 `done`。

這不屬於「C 到期時沒有可採用快照」的已知限制：502 ms 的快照已有合格中間候選。

**確切修法**：不得跳過尚未分類的發布批次後直接推進 `probed_end`。依發布順序搜尋第一個合格候選；若分段限制分類工作量，必須保留未處理批次與游標。補上上述四批／五批對照及期限介於正確、錯誤 C 到期點之間的回歸測試。

### 核對與實跑證據

A01～A14、B01～B04、C01～C09 均有對應測試，沒有移除列。A14 補入雜訊以維持「Q 一直被重置」的前提，理由成立。既有預期修改符合恢復 Q；未見無關斷言放寬。契約、L1 鎖與 VERSION 依裁決不列 finding。

所有 Cargo 命令共用：

```bash
export CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v052-363-quiet-starvation-target
export CARGO_BUILD_JOBS=6
export CARGO_INCREMENTAL=0

nice -n 10 cargo test -p sw-core --features test-fakes --test i363_quiet_starvation -- --test-threads=1
nice -n 10 cargo test -p sw-core --features test-fakes --test command_exec --test i364_gate --test i264_half_line -- --test-threads=1
nice -n 10 cargo test -p sw-daemon --features test-fakes --test bc22_line_quiet_rpc --test dispatch -- --test-threads=1
nice -n 10 cargo test -p sw-core --features test-fakes --lib --test wal_writer i363_ -- --test-threads=1
```

各測試最後一行：

```text
i363_quiet_starvation: test result: ok. 34 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.07s
command_exec: test result: ok. 564 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 101.65s
i264_half_line: test result: ok. 42 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.76s
i364_gate: test result: ok. 34 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.09s
bc22_line_quiet_rpc: test result: ok. 27 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 8.21s
dispatch: test result: ok. 242 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 292.67s
lib i363_: test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 82 filtered out; finished in 0.01s
wal_writer i363_: test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 58 filtered out; finished in 0.00s
```

`dispatch` 的 ignored 為既有 `cap:posix_pty` 案例，不計為通過。

自行構造的反例以既有測試台從 rustc stdin 編譯，未寫入來源檔；執行命令及最後一行：

```bash
nice -n 10 ~/.cache/serialwrap-cargo/solrev-v052-363-quiet-starvation-target/review_i363 review_ --test-threads=1 --nocapture
```

```text
test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 34 filtered out; finished in 0.19s
```

本包無 Python 測試檔變更。測試逐一執行，總時間未超過 15 分鐘；未啟動 daemon、未接觸實體 tty。HEAD 核實為 `65cd863c`，工作樹維持乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正