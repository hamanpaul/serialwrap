> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

累計未修輪數依前輪報告延續；前輪未修且本輪仍未修者加 1。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-fae8a5e-1 | High | 依裁決不處理 | 2 | 寬鬆 regex 的短 prompt 改依日常優先裁決。 |
| V051-2d94b03-1 | High | 已修 `813f0ba9` | 1 | 本輪未見推翻既有修正的產品變更。 |
| V051-ea09000-1 | High | 已修 `6f050937` | 1 | 同上。 |
| V051-ea09000-2 | High | 已修 `6f050937` | 1 | 既有 BC-22 映射保留；本輪新增映射缺口見 B。 |
| V051-6f05093-1 | High | 已修 `f9879442` | 1 | 本輪未見推翻既有修正的產品變更。 |
| V051-6f05093-2 | High | 依裁決不處理 | 1 | 箭頭值分包可提早完成。 |
| V051-f987944-1 | High | 依裁決不處理 | 1 | 含箭頭 cwd 採日常優先規則。 |
| V051-f987944-2 | High | 已修 `9730f79b` | 2 | 先前追溯欄位保留。 |
| V051-630cc19-1 | High | 依裁決不處理 | 1 | 箭頭值分包保護的預期已變更。 |
| V051-630cc19-2 | High | 已修 `9730f79b` | 2 | 與 `V051-f987944-2` 為同一追溯缺口。 |
| V051-9730f79-1 | High | 依裁決不處理 | 1 | 原完整匹配資格裁決已被取代。 |
| V051-9730f79-2 | High | 未修 | 3 | 列 25、26 仍缺指定矩陣，列 141 預期仍與設計不同；見 B-2。 |
| V051-9730f79-3 | High | 已修 `f611abed` | 0 | 先前已核對環境欄位與當時最終 HEAD。 |
| V051-f611abe-1 | High | 依裁決不處理 | 0 | 不再依舊的完整匹配資格裁決重提。 |
| V051-f611abe-2 | High | 未修 | 2 | 逐列映射仍有缺口；列 33 最終 mutation 證據未完成。 |
| V051-f611abe-3 | High | 未修 | 2 | stdout 誤剝部分依裁決接受為已知限制；**evidence 污染部分仍待產品修正與驗證**。 |
| V051-d44a020-1 | High | 未修 | 1 | 列 31 已補 RP 與精確 stdout；列 25、26 仍非 RI／RB 矩陣，列 141 stdout 與設計未對齊。 |
| V051-d44a020-2 | High | 已修 `12a498aa` | 0 | 列 28／29 已拆成各自的 echo／no-echo 向量。 |
| V051-d44a020-3 | High | 未修 | 1 | 已更新為新 baseline log，但先前相同節點紅燈與本次綠燈未一併保留、解釋；baseline 還依賴額外 test-fakes，見 B-4。 |
| V051-d44a020-4 | Medium | 已修 `12a498aa` | 0 | 列 28～30 改等包含指定 RX 的分類事件；惟目前乾淨 HEAD 無法編譯該測試檔。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 範圍與提交順序 | 部分完成 | `d44a020f..b1fb9b21` 有 `12a498aa`、`7c003f7f`、`b1fb9b21`，無 merge。最後一筆改了產品檔中的單元測試；產品 commit 2 未交付。 |
| 前輪四項測試 finding | 部分完成 | 列 28／29 分離、28～30 同步事件已改；列 25／26、141 與 baseline 追溯仍有缺口。 |
| 列 24、36、39、44、132 與 B 表預期 | 部分完成 | 有相應測試或預期修改；列 44 的 post-TX trim 子例刺激與預期不相容，見 B-3。 |
| 列 01、09、28、29、30 與三支指定保護測試 | 部分完成 | 已保留相關 node 或預期；乾淨 HEAD 編譯失敗，尚無本 HEAD 通過證據，也未完成所有本體逐行核對。 |
| r2f2d7 九支測試及列 77 post-TX | 部分完成 | 名稱與測試程式已加入；但提交缺少測試依賴，無法在此 HEAD 執行。 |
| background capture、列 034.03 | 部分完成 | background joined 預期已更新；034.03 有 recovery tuple，但尚無乾淨 HEAD 的實跑驗證。 |
| 六個間歇節點改等明確事件 | 部分完成 | 部分同步點已修改；未取得要求的最終四份並行三輪零失敗證據。dirty-tree daily 中列 077 仍因等待 reader idle 失敗。 |
| case-map 與兩個新增小節 | 部分完成 | [case-map](docs/rust-refactor/reviews/r2f2d4-case-map.md:10) 列出 145 主列、352 表列及兩個小節；列 25／26、37、40、44、141 尚有下列缺口。未逐一完成 352 表列的獨立稽核。 |
| 修前紅綠、列 33 mutation | 部分完成 | 新 log 的測試檔 SHA 與 HEAD 一致；baseline 加了 test-fakes，並非逐位元組的 `f611abed` 產品檔。最終 mutation 未完成。 |
| 甲、乙與 evidence 污染修正 | 未做 | 正式產品邏輯沒有納入本輪提交；因此四項資格、兩種 trim、timeout 出口與 human 保護尚不能驗收。 |
| BC-22、coverage、fragment、L1 登記 | 未做 | 範圍內提交沒有這些交付物。 |
| 完整 sw-core、Windows target、clippy、contracts、policy、lock、登入流程等 gates | 未做 | 實作者已回報尚未執行；本次依要求只嘗試直接相關定向測試，編譯失敗。 |
| 上輪十個失敗結案、乾淨交付 | 部分完成 | 本審查工作樹乾淨；實作者的 daily log 是另一工作樹含三個未提交產品檔的結果，仍有 8 紅，不能作本 HEAD 驗收。 |

## B 新發現

1. **V051-b1fb9b2-1 [High]** [command_exec.rs:1458](crates/sw-core/tests/command_exec.rs:1458) — **乾淨 HEAD 的測試無法編譯。**違反交付可建置測試及證據可追溯要求。定向執行 `cargo test --locked -p sw-core --features test-fakes --test command_exec bc22_daily_row_037 -- --exact`，編譯回報六處錯誤：缺 `clear_prompt_evidence_for_test`、`CommandTxBoundary.line_prefix_before_from`、以及四處缺 `set_regex_wait_enter_hook_for_test`。因此不論篩選哪一列，整個 `command_exec` binary 均不能建置。

   **修法：**在允許的提交順序下交付相容的 test-fakes／產品介面及其測試，再於乾淨最終 HEAD 重跑；不得以另一工作樹的未提交檔案代替提交結果。

2. **V051-b1fb9b2-2 [High]** [command_exec.rs:1567](crates/sw-core/tests/command_exec.rs:1567) — **同類：是，逐列映射與精確預期。**違反情況表逐列對應及精確斷言規則。已確認的缺口：

   - 列 25、26 設計要求 **RI／RB × `abc`／含 NUL**；現各只有一個 prpl 或 Speedport profile，沒有四格指定矩陣。
   - 列 141 設計對 `n+x+P` 要求 `U("X\n"+P)`；[測試](crates/sw-core/tests/command_exec.rs:2510) 與 case-map 卻斷言前面多一個換行的 `U("\nX\n"+P)`，目前沒有取代該預期的裁決。

   **修法：**補齊四格各自的 profile、RX 和精確結果；釐清列 141 記法與實際 stdout 後，取得必要裁決或使測試、表與設計一致。本次未完成所有 352 表列逐格審核，不能宣稱上述是全部缺口。

3. **V051-b1fb9b2-3 [High]** [command_exec.rs:1691](crates/sw-core/tests/command_exec.rs:1691) — 列 44 的 post-TX trim 子例要求保留已被修剪掉的命令。違反「精確刺激與預期一致」及甲的 post-TX 遺失對照要求。此測試先送完整命令，再送超過整個 RX window 的 CR，最後送 `OUT`；它同時斷言 `from < window_start`，卻要求 stdout 包含先前的 `printf R3_TRIM`。實作者的 dirty-tree log 實際得到 `OUT`、`partial=true`，與測試預期不同。

   **修法：**設計可明確保留的命令樣式內容，使它位於修剪後 window 內，再精確斷言不得套用甲；若維持現有刺激，就只能對仍存在的內容訂預期，並另補能證明「不誤剝仍在窗口中的命令樣式內容」的子例。

4. **V051-b1fb9b2-4 [High]** [r2f2d4-case-map.md:14](docs/rust-refactor/reviews/r2f2d4-case-map.md:14) — 修前證據的版本身分不足以支持表中對 `f611abed` 的直接歸屬。違反修前紅綠與 commit 可追溯要求。v5 log 的 `command_exec.rs` SHA 確實等於本 HEAD，但其 baseline `uart_bridge.rs` SHA 為 `99a10532…`，與 `git show f611abed:...` 的 `05bf73c4…` 不同；差異包含額外 test-fakes hook 與測試欄位。表同時沒有保留前輪 005、007、008、033 的失敗 log 與本次 PASS 的結果差異。另列 37／40 的 node 在到達表稱的新預期前，就先執行要求 timeout 的舊斷言而失敗，不能把該 node 的 FAIL 當成新預期本身的紅燈。

   **修法：**明列 baseline 所加的 test-fakes patch、SHA、用途及其對產品路徑的影響；保留前後不一致的兩次結果並調查。將 37／40 的舊保護與新情況拆開，取得裁決後分別記錄各 node 的精確紅綠。

5. **V051-b1fb9b2-5 [High]** [r2f2d4-case-map.md:65](docs/rust-refactor/reviews/r2f2d4-case-map.md:65) — h1 要求的產品、契約、mutation 和驗收尚未交付，回報雖說明等待列 37／40 裁決而停止，**沒有將各缺項逐項寫入 SPEC-GAPS 並附理由**。依本次完整性規則，這是 scope 未完成；尤其 evidence 污染修正尚不存在，無法判定其保護成立。

   **修法：**在裁決後完成產品 commit 2、BC-22／coverage／fragment／L1、最終 mutation 與指定 gates；若仍有無法交付的項目，逐項列入 SPEC-GAPS，寫明原因及可追溯證據。

## 既有碼待辦（不計入結論）

- 已放行的 `/ # ` 案例完成後 stdout 仍保留 `/ `。
- Windows COM 與原生 L1 待編排者驗收；R12 單次 timeout 原因未確定。

本次確認 HEAD 為 `b1fb9b21`、工作樹乾淨。唯一嘗試的定向測試在編譯階段失敗；未跑完整 pytest、Docker、bundle 或原生 Windows 測試。執行環境未提供可核驗的模型與 reasoning 設定，無法證明符合指定配置。

## 對裁決的異議（不計入結論）

無。

結論：需修正