## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-de56290-1 | High | 已修 `de56290f` | 0 | helper 與 case-map 修正未撤回。 |
| V051-f49ea9c-1 | Medium | 已修 `8e9a98a4` | 0 | cwd 還原相關檔案本輪未變。 |
| V051-297ce00-1 | High | 依裁決不處理 | — | 依 h4 拆項裁決第 8 點結案。 |
| V051-92e3346-1 | High | 依裁決不處理 | — | 同上。 |
| V051-a8564f0-1 | High | 依裁決不處理 | — | 同上，按重新界定的範圍核對。 |
| V051-a8564f0-2 | High | 已修 `877bd143` | 0 | 原修正保留；兩份 case-map 逐位元組相同。 |
| V051-cc79a2e-1 | High | 已修 `e5b92c51` | 0 | 188／189 十個子例的 human 在途前提保留。 |
| V051-4d2fdd0-1 | High | 依裁決不處理 | — | deadline 當下注入保留；逐批完成事件依第 9 點留待 h4c。 |
| V051-3c2520f-1 | High | 已修 `dc3f3adf` | 0 | 206 已直接精確比較命令 `result_tail` capture，本輪定向實跑通過。 |
| V051-3c2520f-2 | Medium | 已修 `a68ae26a` | 0 | 190／191 原刺激與完整換行預期未變。 |
| V051-a68ae26-1 | High | 已修 `2e452cac` | 0 | Q−1 ns 的完整 running 出口斷言保留；事件接線仍屬 h4c。 |
| V051-b6874a6-1 | High | 已修 `dc3f3adf` | 0 | 已補重新等待後零 META、終態恰一筆 META；本輪仍停在首個 QuietArmed，未宣稱後段實跑通過。 |
| V051-b6874a6-2 | Medium | 已修 `08ca5e6c` | 0 | 207 保留既有首尾換行；刺激未變，定向實跑通過。 |
| V051-b6874a6-3 | High | 已修 `dc3f3adf` | 0 | 該 HEAD 回報已正式登記 SPEC-GAPS，符合原 finding 允許的替代修法。只結案漏登記；io_worker 歸因與驗收仍未完成。 |

## C 完整性核對

本輪逐一審閱 `08ca5e6c`、`dc3f3adf`，無 merge commit。先前完成項目核對有無被撤回；未重做整包審查。

| 項目 | 狀態 | 證據 |
|---|---|---|
| 188～224、205-RT 測試與逐子例對照 | 完成 `dc3f3adf` | 37 主列加 205-RT，共 60 子例列；所引 55 個不同 nodeid 均存在於本輪編譯的測試清單。 |
| 206／207 修正 | 完成 `08ca5e6c`、`dc3f3adf` | [206 正式 capture 比較](crates/sw-core/tests/command_exec.rs:30277)；本輪兩節點均通過。 |
| 216／217／219 與事件後斷言 | 部分完成 | [217 新斷言](crates/sw-core/tests/command_exec.rs:30372) 已提交；事件後實跑待 h4c，已登記 SPEC-GAPS。 |
| 192／193／195／205 獨立子例 | 完成 `e9facd87` | 七個獨立節點保留，最終 log 逐名列出結果；195 RS／RT 未冒稱安全網後斷言通過。 |
| 201／202／209／210／221／223 產品 Q 向量 | 完成 `a819d2aa`、`b6874a63` | 九個時間節點與 FakeClock／事件比較保留；修前安全網紅燈符合裁決第 2 點。 |
| Q−1 ns 完整 running 出口 | 完成 `2e452cac` | tuple、E、完整 TX、零救援、session、`done_at=null` 均保留；partial=false 符合裁決第 10 點。 |
| 雙鮑率各四種 Q 邊界 | 完成 `a68ae26a` | 八節點與精確 Clock 事件骨架保留；時間資格尚未實跑通過，已列 SPEC-GAPS 待 h4c。 |
| raw log 新斷言 | 完成 `dc3f3adf` | 217 補齊舊決策零記錄與最終筆數；新靜置 schema 仍依拆項留待 h4c。 |
| 列 169 deadline 當下注入 | 完成 `3c2520f5` | 原修正未變；逐批事件依裁決第 9 點留待 h4c。 |
| case-map、修前結果與版本證據 | 完成 `dc3f3adf` | 兩份 case-map 相同；最終驗收 log 的 HEAD 與所列來源 hash 均吻合目前版本。 |
| sw-core 無表外失敗驗收 | 部分完成 | 核算為 2365 passed、78 failed、1 ignored；78 紅均在前輪集合。原 io_worker 失敗未歸因，已正式登記缺口。 |
| sw-daemon 指定範圍驗收 | 部分完成 | 599 passed、5 failed、8 ignored；四個失敗在起點對照重現，一個尚未歸因，已登記 SPEC-GAPS。兩個 handoff 節點依限制排除。 |
| Windows target、clippy、契約、cfg、鎖檔、指定 policy | 完成 `dc3f3adf` | 核對最終 log；policy 為 24 pass、0 fail、2 warn、1 exempt。Windows 僅交叉編譯證據。 |
| h2 稽核與提交邊界 | 完成 `dc3f3adf` | 稽核 435 子例、待核對 0、同源比較 0；本輪只改測試及 case-map，工作樹乾淨。新增列稽核依裁決留待 h4d。 |

上述未完成項目及原因均已列於 [SPEC-GAPS](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h4b-report.md:131)，沒有未登記的缺項。4×3、L1、h4d 與產品接線依拆項排程處理。

## B 新發現

NO FINDINGS。

本輪使用指定獨立 `CARGO_TARGET_DIR` 定向實跑三節點：**2 passed、1 failed**。206、207 通過；217 在首個 `QuietArmed` 安全網逾時，符合修前事件骨架裁決。建置與執行合計約 22 秒。

未重跑完整 pytest、完整 crate、Docker 或 bundle；未修改檔案，未接觸 production daemon、正式設定／狀態或實體 UART。本結論限本輪增量測試修正；受影響 crate 驗收仍未完成。

## 既有碼待辦（不計入結論）

無新增。

## 對裁決的異議（不計入結論）

無。

結論：可放行