> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V052-be1b939-1 | High | 已修 a4e60daa | 0 | 本輪未改 busy 仲裁；相關 core 與 E2E 測試通過。 |
| V052-be1b939-2 | Medium | 已修 0385f36f | 0 | 長 prompt 守門仍通過；4096 字元限制僅適用本輪裁決的退路。 |
| V052-9e0b7da-1 | High | 已修 87696b8d | 0 | `Last login:` 等紀錄已排除；零帳號 TX 回歸通過。但新增排除引入下述缺陷。 |
| V052-9e0b7da-2 | Medium | 已修 87696b8d | 0 | AST 判斷快速路徑；環視改逐前綴判定，原反例及取消、成本測試通過。 |

## B 新發現

**V052-50af186-1 [High] [login_wait.rs:279](crates/sw-core/src/login_wait.rs:279) — 真正登入提示後的同行 log 被當成 shell prompt，拒絕登入。**

- **具體輸入**：出貨 `op3-template`、`timeout_s=2`。初次 probe 逾時後，於虛擬時間 2.5 秒分三批發布，等待者一次看到全部：
  ```text
  第一批：\r\nopi login: 
  第二批：[ 6.0] eth0: port # 
  第三批：3 up\r\n
  ```
  測試台已設定收到帳號後回 `Password:`、收到密碼後回 shell prompt，READY probe 亦有正常回應。
- **預期**：採用真正的 login 邊界，完成登入並回 `Ready`。
- **實際**：`Failed("LOGIN_PROMPT_TIMEOUT")`，TX 為 `["\n"]`。對照組只移除第二批的 `# `，即回 `Ready`，完整帳密與 READY TX 均出現。
- **原因與增量歸屬**：`87696b8d` 新增的 `shell_prompt_after()` 對 `w.text[end..state_end]` 直接套用寬鬆 `prompt_regex`；第二批的 `port # ` 因而否決第一批的真正登入提示。這不是 D8 接受的 prompt 步提早命中，而是新增的登入拒絕，違反第 3 輪明示「正常 log 不得被誤認為 shell prompt 而拒絕登入」。
- **確切修法**：後續 shell 證據須保留實際行界，不得把 login／password 提示所在行的延續片段當成獨立 shell 行。至少從提示行之後的換行才開始尋找後續 prompt，並補上上述切批反例；保留現有真正後續 shell prompt 與 `Last login:` 零帳密 TX 測試。

已逐一核對本輪 4 筆 commit，無 merge commit。A～E 既有斷言未刪除或放寬；Python、golden、契約與鎖檔未改。

實跑命令（依序、單一測試行程）：

```bash
export CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v052-361-login-under-log-target
export CARGO_BUILD_JOBS=6 CARGO_INCREMENTAL=0

for target in i361_login_prompt_under_log login_fsm_full session_core_reprobe_p7 reprobe session_core; do
  nice -n 10 cargo test -q -p sw-core --features test-fakes --test "$target" -- --test-threads=1
done
nice -n 10 cargo test -q -p sw-core --features test-fakes --lib -- --test-threads=1
for target in i361_busy_reprobe_e2e issue311_secret_echo login_retention_rpc; do
  nice -n 10 cargo test -q -p sw-daemon --features test-fakes --test "$target" -- --test-threads=1
done
nice -n 10 cargo test -q -p sw-proto --test pyre_golden -- --test-threads=1
```

各測試最後結果行：

| 測試 | 最後結果行 |
|---|---|
| i361_login_prompt_under_log | `test result: ok. 53 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.29s` |
| login_fsm_full | `test result: ok. 37 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.31s` |
| session_core_reprobe_p7 | `test result: ok. 29 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.07s` |
| reprobe | `test result: ok. 19 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.54s` |
| session_core | `test result: ok. 90 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.81s` |
| sw-core --lib | `test result: ok. 99 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.17s` |
| i361_busy_reprobe_e2e | `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.12s` |
| issue311_secret_echo | `test result: ok. 61 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 48.29s` |
| login_retention_rpc | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.45s` |
| pyre_golden | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.62s` |

自行構造的反例與對照組由 stdin 編譯，未建立原始碼檔；首次編譯缺少 `crossbeam_channel` extern，補齊後成功。執行入口：

```bash
nice -n 10 ~/.cache/serialwrap-cargo/solrev-v052-361-login-under-log-target/review_i361_r3 \
  review_r3_ --test-threads=1 --nocapture
```

最後結果：

```text
test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 53 filtered out; finished in 0.06s
```

失敗即上述 finding。測試使用記憶體替身；未碰 production daemon 或實體 UART。本輪沒有 Python 測試變更，未跑完整 pytest、Docker 或 bundle。工作樹保持乾淨，HEAD 仍為 `50af1866`。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正