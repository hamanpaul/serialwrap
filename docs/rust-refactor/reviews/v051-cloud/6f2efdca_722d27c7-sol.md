## A 前輪 finding 核對

已逐一檢視 `6f2efdca..722d27c7`：只有 `722d27c7`，無 merge commit。下列修復提交均為 HEAD 祖先；本輪未撤回修正或放寬原斷言。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-de56290-1 | High | 已修 `de56290f` | 0 | helper／case-map 修正保留。 |
| V051-f49ea9c-1 | Medium | 已修 `8e9a98a4` | 0 | cwd 還原修正保留。 |
| V051-297ce00-1 | High | 依裁決不處理 | — | 拆項裁決第 8 點。 |
| V051-92e3346-1 | High | 依裁決不處理 | — | 同上。 |
| V051-a8564f0-1 | High | 依裁決不處理 | — | 同上。 |
| V051-a8564f0-2 | High | 已修 `877bd143` | 0 | 五項錯配修正保留。 |
| V051-cc79a2e-1 | High | 已修 `e5b92c51` | 0 | 188／189 human 在途前提保留。 |
| V051-4d2fdd0-1 | High | 依裁決不處理 | — | 裁決第 9 點移交。 |
| V051-3c2520f-1 | High | 已修 `dc3f3adf` | 0 | 206 result_tail 精確比較保留。 |
| V051-3c2520f-2 | Medium | 已修 `a68ae26a` | 0 | 190／191 刺激與換行預期保留。 |
| V051-a68ae26-1 | High | 已修 `2e452cac` | 0 | Q−1 ns running 完整斷言保留。 |
| V051-b6874a6-1 | High | 已修 `dc3f3adf` | 0 | 217 META 筆數斷言保留；產品仍紅。 |
| V051-b6874a6-2 | Medium | 已修 `08ca5e6c` | 0 | 207 換行預期保留。 |
| V051-b6874a6-3 | High | 已修 `dc3f3adf` | 0 | 缺口登記保留。 |
| V051-ae24910-1 | High | 依裁決不處理 | — | 裁決第 14 點。 |
| V051-5284a64-1 | High | 依裁決不處理 | — | 同上。 |
| V051-676fac9-1 | High | 已修 `d42dfbf2` | 0 | 排除入口與原斷言保留。 |
| V051-676fac9-2 | Medium | 已修 `2e8eadac` | 0 | 鎖內保存採用時間保留。 |
| V051-9f88923-1 | High | 已修 `09d66135` | 0 | echo 保護與四向量斷言未修改。 |
| V051-7f596c6-1 | High | 已修 `a43a637e` | 0 | SPEC-GAPS 替代處置保留，不代表功能完成。 |
| V051-4a0c735-1 | High | 已修 `631e977f` | 0 | 缺口登記保留，不代表 h4c6 完成。 |
| V051-01df3e0-1 | High | 已修 `50743511` | 0 | 逐節點失敗、對照與欠缺診斷的登記保留。 |

## C 完整性核對

「完成」僅指該列交付。未完成項沿用前輪已接受的 [SPEC-GAPS 與理由](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h4c5-r2-report.md:13)，本輪[回報](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h4c5c-r2-report.md:29)仍明列缺口，沒有冒稱整體完成。

| 項目 | 狀態 | 證據 |
|---|---|---|
| META 靜置／中間候選欄位、實際 Q、schema／revision、217 轉綠 | 部分完成 | `6f2efdca` 決策資料保留；正式中間候選仍回傳 `None` decision。本次 217 實跑仍為 META 預期 1、實際 0，後續欄位斷言未到達；接線及歷史快照缺口已登記。 |
| §5.2 既有測試逐名處理，含 004／123／124／144 與 124 Q 前續印 | 部分完成 | 前輪成果保留；`722d27c7` 補四個既有節點的產品 Q 配對，均在 §5.2 清單內。greedy-arrow 的 Q 前後配對仍缺、i271 仍待評估，已逐名登記。 |
| 本輪四個產品 Q 配對 | 完成 `722d27c7` | stale 重評、提交後快照、期限前提交、background 排除均保留原斷言。本次四節點各 **1 passed**，各包含 Q＝0 與產品 Q 向量。 |
| case-map 更新 | 完成 `722d27c7` | [新增四列](docs/rust-refactor/reviews/r2f2d6-case-map.md:232)符合實作；target 副本逐位元組相同，未新增 nodeid，也未宣稱 217 通過。 |
| 每輪提交、提交前 sw-core 與失敗登記 | 完成 `722d27c7` | 原始日誌重算 **2453 passed、2 failed、1 ignored**；217 與 management 失敗均寫進 commit／回報。起點同命令結果亦已保存。 |
| Windows GNU、clippy、contracts、lock、cfg、policy | 完成 `722d27c7` | 日誌退出 0，所列來源雜湊吻合 HEAD；policy **24 pass、0 fail、2 warn、1 exempt**。clippy 帶 `--cap-lints warn` 且有 warnings；Windows 為交叉檢查。 |
| sw-daemon 安全範圍與日誌 | 部分完成 | 日誌重算 **604 passed、0 failed、8 ignored**，明確排除兩個 handoff 節點；daemon 測試來源雜湊標頭不完整，回報已揭露此限制。 |
| REMAINING、必要登記與驗收 | 部分完成 | 回報末行具體列出剩餘事項；124 新節點尚缺 binary 4×3 全綠與 L1 登記，原因已登記。工作樹乾淨。 |

早期 snapshot／background 定向日誌的測試檔雜湊不是最終版本；本次以最終完整測試日誌的相符雜湊及獨立定向實跑核對，未將早期結果直接當成最終證據。

## B 新發現

NO FINDINGS。

`722d27c7` 只修改四個 §5.2 既有測試及 case-map，沒有修改產品、契約、Python 基線或凍結鎖。三個 line 配對以 Armed／Committed 事件與 FakeClock 確認 Q 時序；background 在保留產品設定、時鐘不推進時完成。等待上限用作失敗安全網，沒有當作已處理的判準。

本次僅實跑四個修改節點及列 217：**4 passed、1 failed**。217 是已登記且未變更的缺口。本輪增量可放行，**h4c5 整體仍未完成**。

## 既有碼待辦（不計入結論）

- META／schema、§5.2 剩餘配對與列 124 驗收／登記，依既有 SPEC-GAPS 繼續處理。
- `management_ops_commit_failure_is_err` 在本輪完整日誌失敗、起點同條件通過；仍是未歸因的回歸候選。尚未建立與本輪 diff 的因果關係，也不能判為環境問題。

## 對裁決的異議（不計入結論）

無。

本次未修改版本庫檔案，未接觸 production daemon、正式設定／狀態或實體 UART；未跑完整 pytest、Docker 或 bundle 測試。

結論：可放行