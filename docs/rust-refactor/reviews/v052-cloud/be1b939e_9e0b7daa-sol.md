> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V052-be1b939-1 | High | 已修 a4e60daa | 0 | busy 重探在規劃、登入執行前檢查 human 行／半行；有效 agent lease 阻擋規劃。取消會退還 busy 次數。離線半行與規劃後交錯測試通過。 |
| V052-be1b939-2 | Medium | 已修 0385f36f | 0 | 移除 256 字元截斷，原長 prompt 反例已通過；但替代演算法引入下述新缺陷。 |

## B 新發現

**V052-9e0b7da-1 [High] [login_fsm.rs:913](crates/sw-core/src/login_fsm.rs:913) — 提前 login 邊界後，會把已登入的 `Last login:` 訊息當成登入提示，將帳號送入 shell。**

- **反例**：出貨 `op3-template`、`timeout_s=2`、帳號 `root`。初次空行 probe 的回應分兩次發布，在 TX 返回前全部到達：
  ```text
  第一批：\r\nLast login: 
  第二批：Mon Dec 21 12:00:00\r\nroot@opi:~# LOG\r\n
  ```
- **預期／實際**：板子已登入，不應送帳號。實測 TX 卻是 `["\n", "root\n"]`，最後為 `SHELL_PROMPT_TIMEOUT`。初次 prompt 因同行 log 而未命中；login 等待回溯至 probe 邊界後，出貨 `login_regex` 命中第一批的 `Last login: `，隨即執行第 923 行的帳號 TX。
- **增量歸屬**：`9a5de343` 將 login 邊界提前；前版在此時才取得邊界，不會採用已完成的第一批。這不是 D8 接受的寬鬆 **prompt_regex** 提早命中情況。
- **修法**：在 login 步的發布邊界候選加入已登入紀錄的排除，至少排除 `Last login:`；帳號 TX 前不得把這類 banner 視為 getty 提示。保留 B6 的真正 hostname login 情境，新增上述零帳號 TX 回歸。

**V052-9e0b7da-2 [Medium] [login_wait.rs:391](crates/sw-core/src/login_wait.rs:391) — 去掉結尾錨點後搜尋整行，不等價於對各前綴單獨比對，合法自訂 prompt 退步。**

- **反例**：`prompt_regex = (?m)^root@opi:~# (?!.)$`，使用預設 READY probe。初次 probe 回乾淨 prompt；READY 回應同次發布：
  ```text
  echo __READY__deadbeef
  __READY__deadbeef
  root@opi:~# LOG
  ```
- **預期／實際**：前綴 `root@opi:~# ` 單獨比對成功，符合 R361-2，應為 `Ready`；實測為 `NotReady("READY_PROMPT_TIMEOUT")`。
- **原因**：`compile_open_ended` 只移除 `$`／`\Z`。留下的 `(?!.)` 在整行裡看到後面的 `L`，搜尋失敗，根本沒有機會驗證合法前綴。前版逐一驗證前綴可接受此例。
- **修法**：候選搜尋須保留「斷言以候選前綴結尾為輸入終點」的語意。僅對已證明等價的 regex 使用目前快速路徑；其餘使用保持此前綴語意、可取消的判定方式，並補上 lookaround 回歸及成本檢查。

已核對六筆增量 commit，無 merge commit。A～E 相關斷言未見削弱；B6 原較晚到達的案例改名保留。Python、golden、契約與鎖檔未改。密碼仍在 TX 前武裝遮罩，guard 涵蓋密碼後等待。工作樹保持乾淨。

實跑命令如下；所有建置／測試逐一執行：

```bash
export CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v052-361-login-under-log-target
export CARGO_BUILD_JOBS=6 CARGO_INCREMENTAL=0

for target in i361_login_prompt_under_log reprobe session_core_reprobe_p7 session_core i264_half_line i364_gate login_fsm_full; do
  nice -n 10 cargo test -q -p sw-core --features test-fakes --test "$target" -- --test-threads=1
done
nice -n 10 cargo test -q -p sw-core --features test-fakes --lib -- --test-threads=1
for target in i361_busy_reprobe_e2e login_retention_rpc issue311_secret_echo; do
  nice -n 10 cargo test -q -p sw-daemon --features test-fakes --test "$target" -- --test-threads=1
done
nice -n 10 cargo test -q -p sw-proto --test pyre_golden -- --test-threads=1
```

各測試最後結果行：

| 測試 | 最後結果行 |
|---|---|
| i361_login_prompt_under_log | `test result: ok. 47 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.10s` |
| reprobe | `test result: ok. 19 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.29s` |
| session_core_reprobe_p7 | `test result: ok. 29 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.51s` |
| session_core | `test result: ok. 90 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.25s` |
| i264_half_line | `test result: ok. 42 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.12s` |
| i364_gate | `test result: ok. 34 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.84s` |
| login_fsm_full | `test result: ok. 37 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.12s` |
| sw-core --lib | `test result: ok. 95 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.03s` |
| i361_busy_reprobe_e2e | `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 9.56s` |
| login_retention_rpc | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.28s` |
| issue311_secret_echo | `test result: ok. 61 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 45.54s` |
| pyre_golden | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.63s` |

`sw-core --lib` 包含 64 KiB、每批 1 byte 的前綴評估成本測試；此證據限定於該演算法，不代表完整 reader／FSM 的吞吐壓測。

自行構造的兩個反例以 stdin 編譯，未建立原始碼檔；建置產物位於指定 target，執行入口：

```bash
nice -n 10 ~/.cache/serialwrap-cargo/solrev-v052-361-login-under-log-target/review_i361_r2 --test-threads=1 --nocapture
```

最後結果：`test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s`

失敗即上述兩項 finding。證據使用記憶體替身與虛擬時鐘，未啟動 production daemon、未接觸實體 UART。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正