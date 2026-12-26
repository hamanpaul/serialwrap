> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-6744bd9-1 | Medium | 已修 `9daecc931` | 1 | 原報告的四格均通過：同批／分批重顯後晚按 Ctrl-U，以及 shell／op3 未完成輸出停頓後補完。恢復候選時不再立即送出；Q−1 ns 仍等待，靜置到 Q 或連續輸出到新 C 才送出。另一種「停頓後同批出現新 prompt 與半行」見 B-2。 |
| V053-6744bd9-2 | Medium | 已修 `9daecc931` | 1 | 原三格均通過：同批／分批重顯半行及 `cat` 未完成輸出，Ctrl-C 後的新 prompt 都清除 `raw_line_open`，到 Q 才送出。B4 只有裁決指定的 Ctrl-C 格改期望；其餘按鍵仍驗到 W。 |
| V053-6744bd9-3 | Low | 已修 `9daecc931` | 1 | 新測試攔在實際 `Condvar::wait_timeout` 呼叫前讀取等待長度。pending 剩 10 ms 時斷言實收 10 ms，能區分舊版的 50 ms 輪詢。 |
| V053-6744bd9-4 | Low | 已修 `db7c041fe`、`9daecc931` | 1 | 已提交 shell／op3、兩種尾行、同批／逐 byte／固定種子隨機切分共 104 格，批間有時差，失敗可定位種子；使用者文件不再連到待裁決回報。這修掉了原 Low 的具體缺項，不代表已證明任意切分一致。 |

輪數保留前輪累計的 1；本輪四項均已修，不再累加。

## B 新發現

1. **C1：持續 log 不保證在 C 開閘。** 獨立改用 13 ms／4 bytes、31 ms／12 bytes、49 ms／37 bytes 三組。C 前最後一批以換行結束，三組在 C 都是 `running`、各有一筆 agent TX；最後一批多帶下一行的一個字元，三組在 C 都是 `accepted`、零 TX。另以完全相同的資料流連跑三秒，只改切分位置，重現一邊送出、一邊始終不送，見 B-1。
2. **C2：一般輸出不會一律重設，但停頓後的新候選會因切分而晚起算。** 已提交的 Q−1 ns／Q／Q＋1 ns 邊界測試通過；沒有 human 在途時也未新增觀察。反例是在不足期間停頓後，新 prompt 與下一行未完成 log 同批抵達。此時比相同發布時刻的分批版本晚 300 ms 才起算 C，見 B-2。另有 Ctrl-U 清行後兩份觀察不同步的反例，見 B-3。
3. **C5：隨機測試能檢查 Enter 情境，抓不到上述兩種切分差異。** 104 格確實檢查新 human 命令執行中零 TX、最終 prompt＋Q−1 ns 仍等待、到 Q 送出，以及 `done`／stdout=`X`。但這些格都走 Enter 開新行，沒有把同一條持續 log 切在換行兩側並跨過 C，也沒有在 C2 停頓後比較同批暫現的足夠候選。獨立反例的切分間隔是 **0 ns**，不是裁決排除的跨 Q 情況。

**V053-9daecc9-1 [Medium] `crates/sw-core/tests/i264_half_line.rs:2581` — 新 C1 驗收在 C 前刻意補換行，漏掉會一直不開閘的切法。**  
human 送出 `sh job.sh\r`，agent 排隊；收到 prompt 與未完成 log 後，每 20 ms 收到 `x\r\nlog:`。每批原樣交付，首批＋500 ms 及首批＋3 s 都是 `accepted`、零 TX；把每批在 `\n` 之後切成同時刻的兩批，首批＋500 ms 就是 `running`、一筆 TX。兩者的位元組、時鐘及 human 輸入完全相同。提交的測試在 C−1 ns 注入 `end\r\n`，使 `GateQuiet::due` 在唯一受驗的截止點必然看見足夠候選。這裡列的是**本輪 C1 驗收缺口**，不是把既有的 `due` 函式算成新增回歸。  
**修法：**保留原有截止前一格，另加入上述成對切分，兩格都斷言 C−1 ns 零 TX、C 恰一筆 TX。分類時須保留本批內「完成一行、隨即開始下一行」的候選證據，使連續 log 的 C 截止不取決於 reader 恰好在哪個 byte 結束；不要對單純靜置的 human 編輯半行無條件開閘。

**V053-9daecc9-2 [Medium] `crates/sw-core/src/uart_bridge.rs:446`、`:7053`、`:7277` — C2 重啟後忽略同批內曾經足夠的新候選。**  
先收到 `root@t:/# ec`，共同停頓超過 Q。在時刻 `t` 收到 `\r\nroot@t:/# \r\nlog:`，之後每 20 ms 追加文字，至 `t+300 ms` 補完該行，再持續送完整 log。同批版本的 human／pending 都把 C 起點設為 `t+300 ms`；只在新 prompt 後切開、兩批仍同為 `t`，起點就是 `t`。實測 `t+500 ms` 前者仍 `accepted`、零 TX，後者已 `running`、一筆 TX。依 C1 的「同批視同曾足夠」與 C2，兩者的新起點都應是 `t`。  
**修法：**把「本批內新出現過足夠候選」與「批末仍足夠」分開記錄。前者可消耗 `restart_cap`、重設 `first_at`，後者才決定當下能否結案；human 與 pending 共用此結果。不要把重掃到的舊 prompt 前綴當作新證據，否則普通的 `more` 也會提早起算。

**V053-9daecc9-3 [Medium] `crates/sw-core/src/uart_bridge.rs:6947` — Ctrl-U 清行回顯與完整 log 同批時，只結清 human 行，不結清 BC-22 pending。**  
沿用晚按 Ctrl-U 的回歸輸入：畫面為 `root@t:/# ec`，一秒後送 Ctrl-U。單收 `\x08\x08\x1b[K`，到 Q 時 `pending_human=false`；在同一回顯後附上 `\r\nlog\r\n`，human 行有 Q 期限，pending 觀察卻是 `None`。到 Q 時 agent 已 `running`，`pending_human` 仍為 `true`。新增的跨 TX 邊界判定要求 `!complete`，因此漏掉「已還原的 prompt 後面只接完整行」這個合法中間候選。此實驗證明的是 BC-22 狀態分歧，不據此推論命令必然逾時。  
**修法：**只在已確認 Ctrl-U 邊界、且回顯確實將原尾行還原為 prompt 時，讓 pending 同時支援尾端候選與「後綴全為完整行」的中間候選。補測無 log、完整 log、未完成 log 三格，避免放寬一般命令回顯的邊界。

**實跑紀錄**（審查者 `gpt-6.2-astra`；使用指定 `CARGO_TARGET_DIR`，`CARGO_INCREMENTAL=0`）：

| 命令 | 最後結果 |
|---|---|
| `light-slot cargo test --locked -p sw-core --features test-fakes --test i264_half_line` | `test result: ok. 59 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 8.99s` |
| `light-slot cargo test --locked -p sw-core --features test-fakes --lib i415_` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 145 filtered out; finished in 0.00s` |
| `heavy-slot serialwrap-v053 nice -n 10 python3 -`：從 stdin 以 `rustc --test` 編譯 HEAD 測試台與獨立分塊、第二段 C、Ctrl-U 實驗，執行 `review-9daecc9-variants independent_ --nocapture --test-threads=1` | `test result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 59 filtered out; finished in 0.28s` |
| 同法執行 `review-9daecc9-phase independent_ --nocapture --test-threads=1`，斷言三秒同流切分與發送時的 pending 狀態 | `test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 59 filtered out; finished in 0.51s` |

獨立測試以本次重新編譯的 `sw-core` 連結，未寫入測試原始檔。首次嘗試 `light-slot python3 -` 被隊伍拒絕（exit 125），未計為測試，改以表列 heavy-slot 實跑。已逐筆核對 `fd19720d3..9daecc931` 的兩筆提交，無 merge、無 Python 測試變動、無凍結鎖變動。契約檢查與 `git diff --check` 通過，policy 末項 R-27 通過；未跑完整 pytest、workspace 或 bundle，審後工作樹乾淨。

## 既有碼待辦（不計入結論）

沿用前輪：重顯半行後收到完整非同步 log，可能在 shell 編輯列仍有文字時開閘；`i364_human_cat_prompt_like_line_opens_gate_early` 的名稱與斷言相反。前者與 B-3 不同：B-3 是 human **已送 Ctrl-U 清行**後，兩份觀察不同步。

## 對裁決的異議（不計入結論）

無。上述反例不需要放寬 C2，也不依賴已排除的跨 Q 切分。

結論：需修正