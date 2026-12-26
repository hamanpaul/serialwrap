> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-6744bd9-1 | Medium | 已修 `9daecc931` | 1 | 晚按 Ctrl-U、未完成輸出停頓後補完的原回歸仍通過；恢復候選後不立即送出。 |
| V053-6744bd9-2 | Medium | 已修 `9daecc931` | 1 | Ctrl-C 後出現 prompt 的原案例仍在 Q 開閘；其餘按鍵未改成提早放行。 |
| V053-6744bd9-3 | Low | 已修 `9daecc931` | 1 | `i415_pending_deadline_shortens_actual_snapshot_sleep` 實跑通過，檢查的是實際等待長度。 |
| V053-6744bd9-4 | Low | 已修 `db7c041fe`、`9daecc931` | 1 | shell／op3 固定種子切分的原測試仍通過。這證明受測的 Enter 情境，不代表任意切分已一致。 |
| V053-9daecc9-1 | Medium | 已修 `289187ebe` | 1 | 原反例不再需要在 C 前補換行。以 `sh job.sh` 開行，整批、換行後切開及隨機切分均在 C−1 ns 零 TX、C 恰一筆 TX。 |
| V053-9daecc9-2 | Medium | 已修 `289187ebe` | 1 | 停頓後**新 prompt** 與未完成 log 同批時，human／pending 都從該批起算 C，不再晚 300 ms。B-1 是另一個輸入：沒有第二個 prompt，只有舊 log 補完。 |
| V053-9daecc9-3 | Medium | 已修 `289187ebe` | 1 | Ctrl-U 清行後接空後綴、完整 log、未完成 log 三格通過；只擦掉一字的負向格也通過。原本「agent 已送、pending 仍在」的反例已修。 |

## B 新發現

1. **C1：一般命令的持續 log 通過，但不是所有情境都在 C 開閘。** 獨立改用 11 ms／11 字元、27 ms／6 字元、43 ms／53 字元，交叉 shell／op3 與三種切法，18 格均通過。換成 `less` 中按 `q`，只改換行處的切分，實際送出時間便從 500 ms 變成 680 ms（B-2）。
2. **C2：普通文字不會誤啟動新 C，但合法的重新起算仍會漏掉。** 停頓後只追加 `more` 的負向測試通過。若一批內先補完舊 log、再開始下一行，則與同時刻在換行後切開的結果不同（B-1）。
3. **C5：隨機測試能驗出它涵蓋的切分差異，但抓不到上述兩組。** 新增的 C1 隨機格用同一份位元組與發布時刻比對，且檢查命令狀態與 TX；但沒有交叉「停頓後不重印 prompt」或「已有程式輸入半行」。下列成對反例的切分間隔都是 **0 ns**，不是裁決排除的跨 Q 切分。

**V053-289187e-1 [Medium] `crates/sw-core/src/uart_bridge.rs:6996`、`:7106`、`:7327` — 停頓後，同批補完舊 log 又開始下一行，human 與 pending 都漏掉新 C。**  
先收到 `\r\nroot@t:/# \r\nlog:`，共同停頓 1 秒；從 `t` 起每 20 ms 送 `x\r\nlog:`。整批交付時，首個 prompt 的結束位置沒有改變，`new_sufficient` 為假；到 `t+500 ms` 命令仍為 `accepted`、零 TX、`pending_human=true`。只把每批切成同時刻的 `x\r\n` 和 `log:`，到同一截止點已是 `running`、一筆 TX、pending 已清。兩者在 C−1 ns 都尚未送出。  
**修法：**除了辨認新 prompt，也要辨認本批新收到的換行是否曾補完整個後綴，使已保留的中間 prompt 再度足夠。這個轉換可消耗 `restart_cap`；只追加 `more` 不可。human 與 pending 共用該結果，並將上述兩種切法並列驗收。

**V053-289187e-2 [Medium] `crates/sw-core/src/uart_bridge.rs:7107–7112` — 同一個 prompt 在「只能於 C 採用」與「也可於 Q 採用」之間切換，會重設半行的 200 ms。**  
human 執行 `less f` 後按 `q`，agent 排隊；在 `t` 收到 `\r\nroot@t:/# \r\nlog:`，之後每 20 ms 收 `x\r\nlog:` 至 `t+480 ms`。原樣交付，在 `t+500 ms` 已 `running`、一筆 TX。若每次在換行後零間隔切開，pending 同樣在 C 結清，agent 卻是 `accepted`、零 TX；到 `t+680 ms−1 ns` 仍未送，`t+680 ms` 才 `running`。兩者採用的是 `t` 的同一個 prompt，沒有第二個 prompt，也沒有重顯 human 輸入。差別來自 `cap_only` 翻轉時重建 `SettledPrompt`，把發布時刻換成最後一批的時刻。  
**修法：**分開保存 prompt 身分與目前可採用的期限。同一個 prompt 只更新 Q／C 資格，不覆寫供半行 200 ms 使用的發布時刻；真正換了 prompt 才重建。補上 `less`／`q` 的成對測試，兩邊都須在 `max(t+200 ms, t+C)` 恰送一次。

**V053-289187e-3 [Medium] `crates/sw-core/src/uart_bridge.rs:7089–7090`、`:7106–7108` — W 在觀察期內到期後，若重新分類成未完成 log，`command.get.done_at` 會倒填為 W。**  
在 `W−20 ms` 收到足夠 prompt；到 `W+10 ms` 仍為 `accepted`，此時收到 `\r\nlog:`。新分類不能在 Q 採用，當下也沒有可排的 C，故命令正確回 `SESSION_BUSY`、零 TX；但實測 `done_at=1970-01-01T00:00:10+00:00`，不是結束觀察的 `1970-01-01T00:00:10.010000+00:00`。原有 Q9 測試只追加同一行的 `foo`，會走 `candidate.take()` 並記下重判時刻；本輪新增的 `cap_only` 路徑保留了 candidate，跳過該記帳。  
**修法：**以「原本正在觀察，重判後不再有可用期限」的狀態轉換記錄 `line_quiet_rejudged_at`，而非以 candidate 是否變成 `None` 判斷。在 Q9 加入上述換行後半行的格子，精確斷言 `done_at`。

**實跑紀錄。** 審查者 `gpt-6.2-astra`（pi API），HEAD `289187ebe`。以下 `L` 代表指定的 `light-slot cargo test --locked -p sw-core --features test-fakes`。獨立測試以 `heavy-slot serialwrap-v053 nice -n 10 python3 -` 從 stdin 呼叫 `rustc --test`，連結本輪重新編譯的 `sw-core`；執行檔在指定的 `CARGO_TARGET_DIR`，未寫入測試原始檔。

| 命令 | 最後結果 |
|---|---|
| `L --test i264_half_line` | `test result: ok. 64 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 9.17s` |
| `L --test i364_gate --test i364_pending` | `i364_gate`：46 passed；末行 `test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.09s` |
| `L --test i355_orphan_input` | `test result: ok. 50 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.31s` |
| `L --lib i415_` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 145 filtered out; finished in 0.00s` |
| `review-289187e-variants independent_ --nocapture --test-threads=1` | `test result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 64 filtered out; finished in 4.52s` |
| `review-289187e-pairs independent_ --nocapture --test-threads=1`（`running` 後等 WAL TX，再比對筆數） | `test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 64 filtered out; finished in 0.18s` |

已逐筆核對 `75f02df09`、`289187ebe`；無 merge、無 Python 測試變動、無凍結鎖變動，既有 Rust 測試斷言未刪改。`tools.contracts check` 與 `git diff --check` 通過；`policy_check` 為 25 pass／0 fail／2 warn（R-19、R-22）。未跑完整 pytest、Docker 或 bundle。審後工作樹乾淨。

## 既有碼待辦（不計入結論）

沿用前輪：重顯半行後又收到完整非同步 log 的限制，以及 `i364_human_cat_prompt_like_line_opens_gate_early` 名稱與斷言相反。實作者整包日誌中的 `i326` Recover 逾時與兩支 `handoff_stop` 失敗，在所附起點日誌也有相同失敗；本輪未重跑整包，不計為通過。

## 對裁決的異議（不計入結論）

無。

結論：需修正