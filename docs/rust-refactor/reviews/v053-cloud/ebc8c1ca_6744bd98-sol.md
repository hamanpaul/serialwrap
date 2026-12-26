> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

無（本輪沒有前輪報告）。

## B 新發現

### 審查清單逐點結果

1. **任何切分讓閘門在 human 新命令執行中打開（B2、B5）**：同一事件時刻或批間 0～3 ms 的切分下沒有找到。我的隨機切分實驗（4 種出貨 prompt × 6 種尾行 × 10 種切分，共 240 格）在 6744bd98 為 0 格異常。同一實驗在 ebc8c1ca 為 210 格異常，可見實驗能重現原缺陷。批間相隔 Q 以上的情形同意實作者 SPEC-GAP 1，規則上做不到，待裁決。
2. **閘門永遠不開、或沒有 human 時多等（B6）**：
   - 沒有 human 在途時 RX 路徑不多做事，成立（兩個結算函式都提早返回）。
   - 找到一個「永遠不開」的迴歸（V053-6744bd9-2），以及一個反方向「提早打開」的迴歸（V053-6744bd9-1）。
3. **pending_human 與閘門是否同一狀態**：同一個掃描結果、同樣的建立條件。240 格中每格 S1 結束時兩邊觀察摘要一致，切分不影響。但兩邊一起帶有 V053-6744bd9-1 的問題。

### 實際執行的測試

| 命令（皆經 `light-slot`） | 最後一行 |
|---|---|
| 工作樹：`cargo test -p sw-core --features test-fakes --test i264_half_line` | `test result: ok. 54 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.45s` |
| 工作樹：`cargo test -p sw-core --features test-fakes --test i364_gate --test i364_pending --test i355_orphan_input` | 46、15、50 passed，0 failed |
| 工作樹：`cargo check -p sw-core -p sw-daemon`（無 test-fakes，驗 4113207d） | `Finished dev profile`，rc=0，`boundary` 無警告 |
| `python3 -m tools.contracts check` | `"findings":[],"ok":true` |
| `python3 -m policy_check --repo .` | 尾段 R-25、R-27 pass，未見 FAIL |
| 紅燈核對：6744bd98 的 `i264_half_line.rs` 配 ebc8c1ca 產品碼，過濾 `i415_b i415_separate` | `test result: FAILED. 4 passed; 4 failed`（B1、B2、B4、B5 紅；B3、B6、separate_enter 綠） |
| 實驗 `review_*`、`review2_*`、`review3_*`，6744bd98 與 ebc8c1ca 各跑一次 | 見各 finding 的對照 |

- 實驗檔不在工作樹內，放在 `~/.cache/serialwrap-cargo/solrev-v053-v053-rx-target/scratch/{head,base}`（`git archive` 複本，附加在 `i264_half_line.rs` 尾端）。ebc8c1ca 用獨立的 `base-target`。工作樹 `git status` 仍為空。
- 沒有跑：sw-core 整包、sw-daemon 整包、`event_lifecycle`、Windows 交叉編譯。本次 diff 沒有 Python 測試檔，未跑 pytest。

### V053-6744bd9-1 [Medium] `crates/sw-core/src/uart_bridge.rs:6982-6986`、`7202-7206` — 從未足夠的候選也開始計飢餓上限 C，C 之後第一個候選不等 Q 就結案

B1 的紀錄以 `GateQuiet::new(epoch, published_at, rx_at)` 建立，`first_at` 就是那一批的時刻。`GateQuiet::due` 取 `min(last_rx+Q, first_at+C)`，所以 500 ms 之後任何候選一出現就當下結案，human 行與 pending_human 都一樣。ebc8c1ca 的同批情形不建立觀察，候選出現後仍要靜置 Q。

**情境甲（B6，執行中的輸出）**：
- 輸入：human 送 `sh job.sh\r`；+10 ms 收到未完成的行 `root@t:/# make all`（shell profile），或 `# checking deps...`（op3-template `.*[$#] $`）；agent 送 `printf X`；2 s 後該行補完（` -j4\r\n`／`ok\r\n`），之後每 45 ms 持續有輸出。
- 預期（ebc8c1ca 實測）：+0、+100、+300、+499 ms 都是 `accepted/noTX`，+500 ms（C）才送出。
- 實際（6744bd98 實測）：+0 就是 `running/TX`，agent 命令在 human 的輸出進行中送出，等於退回 0.5.2 的行為。起始觀察為 `[Some((10ms,10ms,None)), Some((10ms,10ms,None))]`。

**情境乙（B3，實際的人類反應時間）**：
- 輸入：`\r\nroot@t:/# ec` 同批到達，1 s 後 human 按 Ctrl-U，回顯 `\x08\x08\x1b[K`。
- 預期（B3；ebc8c1ca 同批實測）：回顯當下與回顯＋Q−1 ns 都還在等待。
- 實際（6744bd98 實測）：回顯當下就是 `running/TX`。
- `i415_b3_…` 只測回顯在 +300 ms（早於 C），而且在未修的產品碼上本來就綠，擋不到這個情形。

這與實作者的 SPEC-GAP 2 同源。但回報寫的「同樣存在於起點的分批情形」只對分批成立；同批情形是本輪新造成的，而且情境甲沒有列進 SPEC-GAP。

**修法**：候選由不足恢復為足夠時（含 B1 建立後第一次有候選），把 `first_at` 重設為該批的發布時刻，human 行與 pending 兩處一起改，即 SPEC-GAP 2 的做法乙。這樣分批與同批仍一致（B5），B3 得到完整的 Q，情境甲回到 ebc8c1ca 的行為。這會改到 issue 415 G2「沿用原 first_at」的分批行為，需編排者裁決。若裁決維持做法甲，至少 B1 建立的紀錄要等第一個足夠候選才起算 C，並把分批與同批的差異明列。

補測試：情境乙（分批、同批各一格，斷言回顯＋Q−1 ns 等待、＋Q 開閘）與情境甲。

### V053-6744bd9-2 [Medium] `crates/sw-core/src/uart_bridge.rs:7357-7361` — 重新分類狀態下的 Ctrl-C 不再結束半行，閘門卡到 W 之後仍不開

新增的條件讓 `human_lines == 1` 且觀察沒有候選時不登記 `ctrl_c` 邊界。這同時改掉了 ebc8c1ca 已有的分批行為，也與 `docs/command-completion.md:105` 規則 3（Ctrl-C 之後出現 prompt 即結束半行）及第 52、140 行教的排除方式相反。

**情境甲（取消打到一半的行）**：
- 輸入：`sleep 5\r`、先打 `ec`、agent 送 `printf X`；prompt 與 `ec` 重顯（分批或同批）；300 ms 後 human 按 Ctrl-C；板端回 `^C\r\nroot@t:/# `。
- 預期（ebc8c1ca 實測，分批與同批皆然）：回顯＋Q 時 `running/TX`，`raw_line_open=false`。
- 實際（6744bd98 實測，兩者皆然）：一直 `accepted/noTX`、`raw_line_open=true`，W 到期回 `SESSION_BUSY`。之後新送的命令直接回 `pending_human`／`human_line_stuck`，要等 human 再按 Enter 或 Ctrl-U。

**情境乙（B6，中斷執行中的程式）**：
- 輸入：`cat f\r`，輸出為 `root@t:/# ls\r\npartial`（樣式行加未完成尾行）；human 按 Ctrl-C；板端回 `^C\r\nroot@t:/# `。
- 預期（ebc8c1ca 實測）：prompt＋Q 後 `running/TX`。
- 實際（6744bd98 實測）：`accepted/noTX`、`raw_line_open=true`。
- 文件新寫的「一般程式中的 Ctrl-C 仍沿用既有規則」因此不成立。

B4 的「其他不含 Enter 的按鍵一律算 prompt 上的半行」在 ebc8c1ca 的意思是不走 200 ms 的程式輸入判定，半行本身仍可由規則 3 結束。把 Ctrl-C 也排除是 B4 字面與 B6 的衝突，依 brief 應列 SPEC-GAP，而不是直接改掉分批行為。

**修法**：
- 還原為 `human.half_line.ctrl_c = (tail.last() == Some(&CTRL_C)).then_some(submit.boundary);`。
- `i264_half_line.rs:2366` 的 `\x03` 格移出 W 到期那組，改成「prompt 出現後靜置 Q 開閘」，並補情境甲（分批、同批）與情境乙。
- `docs/command-completion.md:128`、`docs/serialwrap-spec.md:247`、changelog 中「重新分類後的 Ctrl-C」字樣刪除。
- 若編排者確實要 Ctrl-C 也等 W，須明文裁決，並同步修改規則 3 與第 52、140 行，且不得影響情境乙。

### V053-6744bd9-3 [Low] `crates/sw-core/src/uart_bridge.rs:5513-5517`、`5741-5744`（496dad46）— 沒有對應測試

邏輯本身沒有問題：已過期的期限被濾掉，不會空轉。但修正前後的差異只是實時最多少等一次 50 ms 輪詢，本次沒有任何測試會因還原而轉紅。建議在回報註明無法決定性測試的理由，或以 park 的喚醒時刻做一格斷言。

### V053-6744bd9-4 [Low] 測試與文件

- `i415_b5_…` 只用測試台的 `(?m)^root@t:.*# `，各批同一時刻。建議加入 `SHIPPED_PROMPTS` 與批間小於 Q 的時間差；我的 240 格在現行程式通過，可直接沿用。
- `docs/command-completion.md:128`、`docs/serialwrap-spec.md:247` 與 changelog 把使用者文件指向 `reviews/v053-rx-round1.md` 的待裁決事項。裁決後應改成確定的敘述。

### 對實作者 SPEC-GAP 的意見（不計入結論）

- SPEC-GAP 1（B5 跨 Q）：同意做法甲，已送出的 TX 無法收回。
- SPEC-GAP 2：見 V053-6744bd9-1，建議做法乙。
- SPEC-GAP 4（`event_lifecycle::shutdown_aborts_long_handler_within_budget`）：我沒有實跑。本輪 diff 只動 sw-core 的閘門結算與測試台逾時，靜態上看不出與 event handler 回收的關聯。回報中單檔數字為 5049／5099 ms，門檻 5100 ms，餘裕只有 1～51 ms，歸因仍需編排者的 host 基線。

## 既有碼待辦（不計入結論）

- 重顯的半行之後來一行完整的非同步 log，閘門會在 `ec` 還留在 shell 行上時打開。輸入：`\r\nroot@t:/# ec`（分批或同批），100 ms 後 `\r\n[   12.345678] eth0: link up\r\n`，human 沒有再按鍵。ebc8c1ca 與 6744bd98 實測相同：`running/TX`，TX 序列為 `sleep 5\r`、`ec`、`printf X\n`，板端會執行 `ecprintf X`。原因是 `root@t:/# ec\r\n` 補成完整行後成為中間候選，200 ms 判定看到最後一行是空行就認定沒有重顯。
- `i364_human_cat_prompt_like_line_opens_gate_early` 的名稱與斷言相反（實作者已列）。

## 對裁決的異議（不計入結論）

- B5「分批與同批結果必須一致」加上 issue 415 G2「`first_at` 不重設」，會把「C 從一個隨後被否定的候選起算」推廣到所有帶 prompt 前綴的未完成行，失敗情境即 V053-6744bd9-1 情境甲。建議 G2 改為候選恢復時重設 C 的起點。
- B4 若本意包含 Ctrl-C，失敗情境即 V053-6744bd9-2 情境甲：human 取消一行後離開，agent 被擋到有人回來按鍵為止。建議 B4 明文排除 Ctrl-C，沿用規則 3。

結論：需修正