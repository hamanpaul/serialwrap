## A 前輪 finding 核對

本輪只新增公式模組及其宣告；前輪相關測試、case-map、契約與既有產品流程均未修改。原修正 commit 均為目前 HEAD 的祖先，兩份 case-map 仍逐位元組相同。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-de56290-1 | High | 已修 `de56290f` | 0 | helper 與 case-map 修正保留。 |
| V051-f49ea9c-1 | Medium | 已修 `8e9a98a4` | 0 | cwd 還原修正未變。 |
| V051-297ce00-1 | High | 依裁決不處理 | — | 依 h4 拆項裁決第 8 點結案。 |
| V051-92e3346-1 | High | 依裁決不處理 | — | 同上。 |
| V051-a8564f0-1 | High | 依裁決不處理 | — | 同上，不重新開啟原範圍 finding。 |
| V051-a8564f0-2 | High | 已修 `877bd143` | 0 | 原錯配修正保留，兩份 case-map 相同。 |
| V051-cc79a2e-1 | High | 已修 `e5b92c51` | 0 | 188／189 的 human 在途前提保留。 |
| V051-4d2fdd0-1 | High | 依裁決不處理 | — | 原項依拆項結案；逐批事件現屬 h4c，列於 C。 |
| V051-3c2520f-1 | High | 已修 `dc3f3adf` | 0 | 206 的正式 `result_tail` 精確比較保留。 |
| V051-3c2520f-2 | Medium | 已修 `a68ae26a` | 0 | 190／191 刺激與完整換行預期未變。 |
| V051-a68ae26-1 | High | 已修 `2e452cac` | 0 | Q−1 ns 完整 running 出口斷言保留。 |
| V051-b6874a6-1 | High | 已修 `dc3f3adf` | 0 | 217 的零 META 與終態恰一筆斷言保留。 |
| V051-b6874a6-2 | Medium | 已修 `08ca5e6c` | 0 | 207 換行修正保留。 |
| V051-b6874a6-3 | High | 已修 `dc3f3adf` | 0 | 原 finding 的缺口登記仍存在；不代表失敗已歸因或驗收完成。 |

## C 完整性核對

逐一審閱 `dc3f3adf..ae24910e`：只有 `ae24910e`，無 merge commit，合計新增 31 行。

| 項目 | 狀態 | 證據 |
|---|---|---|
| Q 純計算公式與單元測試 | 完成 `ae24910e` | [line_quiet.rs:4](crates/sw-core/src/line_quiet.rs:4)。三個指定鮑率、零鮑率、7E2、飽和向量均通過本輪實跑。 |
| 每 session Q 保存、attach／換 profile 重算、適用範圍排除 | 部分完成 | 只有公式；搜尋確認沒有產品呼叫端。非整數 stop bits 問題已列 SPEC-GAPS，其餘未完成理由未登記。 |
| raw RX／發布使舊靜置失效，採用前重驗 | 未做 | 本輪未改等待或 snapshot 流程；僅列 REMAINING。 |
| 中間候選、human 保護、期限優先、220／224 U 出口 | 未做 | 本輪未改候選與期限流程；僅列 REMAINING。 |
| 控制事件不阻塞及 Service／RPC 接線證據 | 未做 | 無相關程式、測試或本輪接線證據；僅列 REMAINING。 |
| 靜置 META 欄位、使用 Q 與 schema 同步 | 未做 | 契約及記錄流程未變；僅列 REMAINING。 |
| 設計 §5.2 指定既有測試逐名處理及配對節點 | 未做 | 測試目錄與起點完全相同；僅列 REMAINING。 |
| Q override 讀取、事件發送、產品預設隔離行為測試 | 未做 | 仍只有既有骨架；本輪列 196 實跑等不到 `QuietArmed`。 |
| 169.01～169.03 改等逐批完成／未提交事件 | 未做 | 三個子例未修改；回報承認尚未實作，未附未完成理由。 |
| h4a／h4b 全部測試轉綠 | 未做 | 列 196 本輪仍失敗；回報未宣稱已轉綠，但 SPEC-GAPS 未說明產品接線尚未完成的原因。 |
| crate、4×3、Windows target、clippy 與最終檢查 | 部分完成 | 回報列出契約／鎖／cfg、提交前 policy；其餘及提交後驗收未完成，僅列 REMAINING。 |
| 表外失敗完整收齊及起點對照 | 部分完成 | 前輪缺口仍保留於 SPEC-GAPS，未冒稱已完成歸因。 |

## B 新發現

**V051-ae24910-1 [High] — 同類：是（scope 交付完整性；本次為重新界定後的 h4c）**  
[line_quiet.rs:4](crates/sw-core/src/line_quiet.rs:4) — **本項仍只有未接線的公式，C 表所列主要交付與驗收未完成，且未依要求在 SPEC-GAPS 逐項附理由。**

違反本項範圍第 1～6 點、拆項裁決第 2／3／9／11 點，以及「完整性核對」的缺口登記規則。

具體情境：115200、8N1 的一般 line 命令送出 `printf X`，收到 `printf X\r\nX\r\nroot@t:/# `。列 196 預期產品發出 `QuietArmed`，並於 Q−1 ns 維持 running；本輪定向實跑在 [command_exec.rs:12005](crates/sw-core/tests/command_exec.rs:12005) 等待該事件逾時，尚未進入邊界斷言。新增公式沒有產品呼叫端，無法完成這條正式路徑。

同一交付規則下尚缺的範圍為：session Q 計算／重算、一般 line 與各排除入口、RX／發布後失效及重驗、中間候選與 human 保護、期限及 220／224 出口、控制／RPC、META／schema、§5.2 測試及配對、169 三子例事件、產品預設隔離測試，以及指定驗收。

[h4c 回報:11](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h4c-report.md:11) 的 SPEC-GAPS 登記了 stop bits、表外比較及硬體證據問題；上述主要工作只列於 REMAINING，沒有未完成理由。stop bits 歧義也不能解釋整數 UART 設定路徑全部未接線，回報本身亦明言其餘整數情境可繼續。

**確切修法：**完成上述產品接線、schema、指定測試及驗收；確實無法完成的項目，逐項在 SPEC-GAPS 登記具體原因與受影響驗收，不能僅列 REMAINING。

本輪未發現公式骨架另有計算缺陷。使用指定獨立 target 定向實跑：公式 **1 passed**；列 196 **1 failed**，停於首個事件安全網。建置與執行合計約 15 秒。未執行完整 pytest、完整 crate、Docker 或 bundle；工作樹仍乾淨，未修改檔案，未接觸 production daemon、正式設定／狀態或實體 UART。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正