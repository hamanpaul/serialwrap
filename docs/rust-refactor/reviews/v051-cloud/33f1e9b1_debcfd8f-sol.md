## A 前輪 finding 核對

已核對所列修正 commit 均在 HEAD 歷史中。本輪僅 `debcfd8f` 一個 commit，無 merge commit。

前五個未結編號仍屬同一結構收斂事項，不重複計數。`V051-33f1e9b-1` 列明的 24 個子例已修；全面稽核的剩餘缺口另見 B-1。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-9aec541-1 | High | 已修 `6c8d4fb1`、`9dc20639` | 0 | 原修正保留。 |
| V051-9aec541-2 | High | 已修 `d6a705b6` | 0 | 整合分支重驗要求仍有效。 |
| V051-9aec541-3 | Medium | 已修 `9dc20639` | 0 | 原修正保留。 |
| V051-9dc2063-1 | High | 已修 `d6a705b6` | 0 | 原修正保留。 |
| V051-9dc2063-2 | Medium | 已修 `d6a705b6` | 0 | 原修正保留。 |
| V051-9dc2063-3 | Medium | 已修 `e40957b4` | 0 | 沿用已修結論。 |
| V051-5e51be4-1 | High | 已修 `60dfe932` | 0 | 原修正保留。 |
| V051-5e51be4-2 | High | 已修 `d300b67a` | 0 | 原出口斷言及屏障保留。 |
| V051-5e51be4-3 | High | 已修 `89cffb6c` | 0 | 沿用已修結論。 |
| V051-5e51be4-4 | High | 已修 `89cffb6c`、`60dfe932` | 0 | 沿用已修結論。 |
| V051-989c887-1 | High | 已修 `d300b67a` | 0 | 跨 poll 分類屏障保留。 |
| V051-989c887-2 | High | 已修 `81f05a15` | 0 | 原修正保留。 |
| V051-5856942-1 | High | 已修 `d300b67a` | 0 | `978642d6` 補強保留。 |
| V051-5856942-2 | Medium | 已修 `d300b67a` | 0 | 後續 `matched=false` 觀察保留。 |
| V051-d300b67-1 | High | 未修 | 6 | 全部宣稱欄位的獨立觀測尚未完成，見 B-1。 |
| V051-978642d-1 | High | 未修 | 5 | 同一結構缺口。 |
| V051-643d684-1 | High | 未修 | 4 | 稽核表仍有待核對項。 |
| V051-470874f-1 | High | 未修 | 3 | 完整 helper 驗證仍未完成。 |
| V051-b136ac6-1 | High | 未修 | 2 | 尚不能成立全部子例逐欄驗證。 |
| V051-33f1e9b-1 | High | 已修 `debcfd8f` | 0 | 069.01～12、071.01、073.01～03、083.01～04、085、088.01～03 均改用實際 TX；預期獨立建構。073.03 另以 evaluator 屏障固定觀測出口。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1．指定子例改接獨立 TX | 完成 `debcfd8f` | 逐一核對刺激前邊界、WAL／device 實際值及預期位元組；069 依三種 human 狀態列出獨立字面預期。 |
| 2．全面掃描、修正同源比較、稽核待核對為 0 | 部分完成 | 腳本四種同源表達式探針均被抓到；以 HEAD 在記憶體重新產表，與交付表逐位元組一致，但仍為 **124 個呼叫待核對、exit 1**。實作者已回報未完成；SPEC-GAPS 僅解釋純分類器，未解釋其餘一般測試的缺項，見 B-1。 |
| 3．額外 TX 抽樣變異 | 完成 `debcfd8f` 對應證據 | [變異 log](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h2i-logs/mutation-final.log:42) 顯示 073.01 因實際 `QQ`、預期 `Q` 轉紅；控制組 1 passed。兩份 log 的測試檔 SHA 均與 HEAD 相符，控制組產品檔 SHA 亦相符。 |
| 4．驗收 | 完成 `debcfd8f` 對應證據 | 最終 log 核計 sw-core **2325 passed、0 failed、1 ignored**；修正後 4×3 本項節點無失敗。contracts、lock 通過；policy **24 pass、0 fail、2 warn、1 exemption**。均記錄最終測試檔 SHA `0701327b…`。 |
| 禁止事項與凍結邊界 | 完成 `debcfd8f` | diff 僅一個測試檔；未改產品、契約、鎖檔，未新增、刪除或改名節點，未放寬既有斷言。 |

本次自行執行 `command_exec` 的 `bc22_daily_row_0` 定向集合：**103 passed、0 failed**。未跑完整 pytest、完整 Rust suite、Docker 或 bundle；建置使用指定 cargo cache。

## B 新發現

### V051-debcfd8-1 [High] — 同類：是 — 全面同源比較收斂尚未完成

**位置：**[command_exec.rs:17834](crates/sw-core/tests/command_exec.rs:17834)、[稽核表:16](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h2-field-audit.md:16)。

**違反規則：**brief「要做的事」第 2 項要求全面修正各欄位的同源比較、待核對數必須為 0；12-04 結構收斂裁決要求宣稱欄位有實際觀測，不適用者明寫不宣稱。

稽核結果為 **124 個呼叫**，涉及 `evidence_before` 120 處、`command_tx` 4 處、`evidence_after` 4 處、`session` 5 處；欄位數有重疊，不能解讀為 124 個獨立產品缺陷。

具體仍未成立的路徑：

| 路徑 | 尚未成立的比較 |
|---|---|
| 071.03～071.06：silence／absolute deadline × echo／no-echo，HumanTx effect guard 已建立、pump 尚未放行 | 實際 session 參數直接填 `"READY"`，預期也填 `"READY"`；E 前亦兩側填同一常數。 |
| 其餘一般測試的 E 前出口 | 119 個呼叫仍把相同常數傳入實際值與預期值；完整定位列於稽核表「自我比較」節，並可對照其逐子例列。另含 `bc22_daily_row_098_099_natural_sequence` 的兩個呼叫。 |
| 033.02、057.01～15、080.02.01～40、150.02～06 | 四個 helper 呼叫以空 TX、`None`、`"N/A"` 互相比較。這 61 個純單元子例已由實作者列入 SPEC-GAPS，仍須完成不宣稱的正式表達。 |

**具體失敗情境：**071.03～06 若出口的真實 session 為 `ATTACHED`，應因預期 `READY` 而紅；目前呼叫只會比較 `"READY" == "READY"`，該欄無法發現錯誤。同樣地，E 前實際為 ∅、預期為 P 時，傳入兩個 `Some(P)` 仍會通過。

一般 E 前缺項並未由「純分類器沒有真實 session／TX」這個 SPEC-GAPS 理由涵蓋。因此本項屬**未完成的驗收範圍**，不是本輪新增的產品行為缺陷。

**確切修法：**依[完整自我比較清單](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h2-field-audit.md:18)逐項處理：刺激前保存真正的 E；在明確出口讀取真實 session；預期獨立建構。純單元測試不具備的出口，改用明確的不宣稱及理由。保留腳本的非零退出，重產待核對為 0 的表，再執行受影響驗收。

## 既有碼待辦（不計入結論）

- 最終 4×3 中，`self_test_during_recover_after_boot_done_is_passive` 失敗一次；沿用由 r2w 處理的裁決。
- 首批 4×3 的 `i309_terminal_snapshot_last_seq_excludes_post_snapshot_rx`、`i294_r17_profile_switch_rejects_old_regex_prompt_for_both_timeouts` 各失敗一次；尚無本輪起點同條件對照，不能確認成因。
- 前輪記錄的 `self_test_during_recover_stays_busy_when_wal_health_recovers`、`i309_background_capture_waits_for_rx_inflight_before_finalizing` 保留待辦，本輪未重跑。

## 對裁決的異議（不計入結論）

無。

未修改原始碼或文件；審查工作樹保持乾淨。

結論：需修正