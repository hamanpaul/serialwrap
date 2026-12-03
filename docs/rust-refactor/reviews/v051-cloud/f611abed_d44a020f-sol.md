> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

「累計未修輪數」沿用前輪數字；前輪列為未修且本輪仍未修者加 1。前輪新發現且本輪仍未修者記為 1。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-fae8a5e-1 | High | 依裁決不處理 | 2 | 寬鬆 regex 的短 prompt 行為已由日常優先裁決取代。 |
| V051-2d94b03-1 | High | 已修 `813f0ba9` | 1 | 本輪無產品邏輯變更。 |
| V051-ea09000-1 | High | 已修 `6f050937` | 1 | 本輪無產品邏輯變更。 |
| V051-ea09000-2 | High | 已修 `6f050937` | 1 | 既有 BC-22 案例映射保留；新情況表另見 B。 |
| V051-6f05093-1 | High | 已修 `f9879442` | 1 | 本輪無產品邏輯變更。 |
| V051-6f05093-2 | High | 依裁決不處理 | 1 | 箭頭值分包允許提早完成。 |
| V051-f987944-1 | High | 依裁決不處理 | 1 | cwd 含箭頭的 greedy match 行為已改由日常優先規則處理。 |
| V051-f987944-2 | High | 已修 `9730f79b` | 2 | 前輪確認的追溯欄位保留。 |
| V051-630cc19-1 | High | 依裁決不處理 | 1 | 箭頭值分包保護的預期已經裁決改變。 |
| V051-630cc19-2 | High | 已修 `9730f79b` | 2 | 與 `V051-f987944-2` 為同一追溯缺口。 |
| V051-9730f79-1 | High | 依裁決不處理 | 1 | 原完整匹配限制的裁決已被取代。 |
| V051-9730f79-2 | High | 未修 | 2 | 有 case-map 與空匹配測試，但逐列精確映射仍有缺口；見 B-1、B-2。 |
| V051-9730f79-3 | High | 已修 `f611abed` | 0 | 前輪已核對指定環境欄位與最終 HEAD。 |
| V051-f611abe-1 | High | 依裁決不處理 | 0 | 擁有者明定不得依舊裁決重提；核心重設計尚未提交。 |
| V051-f611abe-2 | High | 未修 | 1 | 逐列映射仍不完整；第 33 列已有分類與 recovery 測試，但最終 mutation 證據尚未完成。 |
| V051-f611abe-3 | High | 未修 | 1 | [行首判定](crates/sw-core/src/uart_bridge.rs:4083) 仍在 `trimmed == from` 時回傳行首；本輪未提交產品修正。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 範圍與提交順序 | 部分完成 | `f611abed..d44a020f` 有四個測試／對照表提交，沒有 merge，也沒有產品 commit 2。實作者已回報停止原因。 |
| Case-map：列 01～145、子例及精確映射 | 部分完成 | 有追蹤版及實作者工作樹的 target 版，SHA-256 相同；但第 25、26、28、29、31、141 列有下述映射或刺激缺口。 |
| 每列測試及精確斷言 | 部分完成 | `1dff1598` 新增 daily 節點；部分節點直接呼叫既有近似測試，未驗證表中指定向量，見 B-1、B-2。 |
| Windows COM P7 Linux 等價測試 | 完成 `1dff1598` | 有具名 `bc22_daily_cap_windows_com_p7_login_ready_no_echo_equivalent`；不代表原生 COM 驗證。 |
| 第 33 列非空 match 與 mutation | 部分完成 | 有 ActorRig recovery 和分類器測試；實作者回報最終 mutation 未執行。現有舊 mutation log 使用的是修前工作樹，不足以作最終測試檔證據。 |
| 修前紅燈及 regression 分類 | 部分完成 | 紅燈 log 的測試檔 SHA 與 `d44a020f` 一致，但表內多列誤標 baseline 綠，見 B-3。 |
| 真實 shell、明確事件與 FakeClock | 部分完成 | 多數新向量有分類掛鉤；第 28、29、30 列沿用代理進度訊號，見 B-4。 |
| 完成／裁切／evidence 分離、行首與 human 保護 | 未做 | 產品 commit 2 未提交；實作者已列出規則衝突及表外失敗，等待編排者裁決。 |
| 表外既有測試失敗一次收齊 | 部分完成 | 實作者提供 dirty tree 的完整 crate log 與五支既有失敗；該 log **不是**提交後 `d44a020f` 產品的驗收證據。 |
| BC-22 契約、coverage、L1、fragment | 未做 | 本輪 diff 未含這些檔案；實作者已回報 commit 2 與登記尚未完成。 |
| 最終 gates 與保護測試 | 部分完成 | 實作者回報完整 crate 為 10 個失敗，其中包含指定保持綠燈的 `i294_r2_echo_line_start_prefix_prompt_completes_without_rescue`；其餘 gates 未執行並已回報。 |

## B 新發現

1. **V051-d44a020-1 [High]** [command_exec.rs:3704](crates/sw-core/tests/command_exec.rs:3704) — **同類：是，與前輪逐列映射缺口同類。**違反「每列使用指定刺激並精確斷言」及不變式 5、21。已確認以下路徑沒有對應的指定測試：

   - **列 25、26**：設計要求 RI／RB、`abc` 或含 NUL 輸出接 P；實際 wrapper 呼叫的是 prpl／Speedport 兩種 prefix profile 測試，沒有執行該 RI／RB 矩陣。
   - **列 31**：表稱 RP、E 空、trim 後精確 `DP("TAIL")`；實際只呼叫 [既有 RI 測試](crates/sw-core/tests/command_exec.rs:5616)，其 stdout 只斷言 `ends_with("TAIL")`。例如輸出多出前綴時仍可通過，也未測 RP 的 trim 路徑。
   - **列 141**：設計指定 RT suffix-only regex 與 pending human；[測試](crates/sw-core/tests/command_exec.rs:1958) 加入了完整行 regex 分支，因此無法單獨證明 suffix-only fallback 在 human pending 時被拒絕。表的 stdout `U("\nX\n"+P)` 也與設計的 `U("X\n"+P)` 不一致，需依規則與記法裁決核對。

   **修法：**各列新增或改為真正執行設計指定的 profile、RX、evidence 與 human 狀態；逐欄精確斷言結果、TX、evidence 和 session，並同步修正 case-map。

2. **V051-d44a020-2 [High]** [command_exec.rs:3706](crates/sw-core/tests/command_exec.rs:3706) — **同類：是，與前輪逐列映射缺口同類。**列 28 與 29 都呼叫同一個先跑 no-echo、再跑 echo 的迴圈；因此 echo 子例失敗時，列 29 也失敗，無法把紅燈歸屬到表所宣稱的 no-echo 列。實作者的 dirty-tree full-crate log 已出現此情況。另外 [case-map](docs/rust-refactor/reviews/r2f2d4-case-map.md:58) 的 029.01、029.02 重複同一刺激，並把 clear 後未知行首的列 28 預期標為 `D`，與本次行首規則衝突已由實作者回報待裁決。

   **修法：**拆開 echo／no-echo 的獨立向量與 nodeid，使每列只因自身斷言失敗；依裁決處理 clear 後行首，逐列更新表與紅綠證據。

3. **V051-d44a020-3 [High]** [r2f2d4-case-map.md:24](docs/rust-refactor/reviews/r2f2d4-case-map.md:24) — 違反 case-map 必須精確記錄修前紅燈與 regression 的要求。表把 **005、007、008、033** 等列標成修前已綠，但指定的 [修前 log](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/evidence/red-f611abed-command-exec.log:46) 實際列為 `FAILED`；例如第 33 列在該次執行回 `PROMPT_TIMEOUT`，而表稱 baseline 保持綠。這會使 reviewer 無法依表區分修復紅燈與 regression。第 33 列本次單獨重跑為 1 passed，尚不能據此解釋先前失敗原因。

   **修法：**逐 nodeid 以最終測試檔重核 log，標明實際紅綠及失敗斷言；對結果不一致的列調查後保留兩次證據，不把未確認結果標成 regression。

4. **V051-d44a020-4 [Medium]** [command_exec.rs:680](crates/sw-core/tests/command_exec.rs:680) — 違反新測試只能以明確事件確認處理完成的要求。列 **28、29** 共用的 fixture，以及列 **30** 的同類等待，以 snapshot 檢查次數增加且 end 至少為注入前舊值，當成新 RX 已分類。若 evaluator 恰在注入前再次檢查舊 snapshot，計數已增加且舊 end 已滿足條件，測試就可能在裸 identity／尾行尚未分類時推進 FakeClock 或注入下一段，造成負載相關假綠或偶發失敗。

   **修法：**等待包含該段 RX 的具名 snapshot 分類事件，並在釋放後才推進 FakeClock 或注入下一段；依實際復用的其他 daily wrapper 一併核對同種代理訊號。

## 既有碼待辦（不計入結論）

- 已放行的 `/ # ` 案例完成後 stdout 仍保留 `/ `。
- Windows COM 與原生 L1 待編排者驗收；R12 單次 timeout 原因未確定。

## 對裁決的異議（不計入結論）

無。

本次唯讀審查確認 HEAD 為 `d44a020f`、工作樹乾淨；定向執行 `bc22_daily_row_033` 為 **1 passed**。未跑完整 pytest、Docker、bundle 或原生 Windows 測試。145 列尚未逐子例完成獨立核對，以上 finding 是已確認的缺口，不表示其餘列均已驗證。執行環境未提供可核驗的模型識別，無法證明本次使用指定的模型與 reasoning 設定。

結論：需修正