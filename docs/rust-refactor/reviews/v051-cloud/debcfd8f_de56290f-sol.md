## A 前輪 finding 核對

已核對原修正 commit 均在 HEAD 歷史中。本輪三個 commit，無 merge commit；只改測試與情況表。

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
| V051-d300b67-1 | High | 已修 `9c0f20c0`、`2633e368`、`de56290f` | 0 | 宣稱欄位改接獨立觀測；純單元明確不宣稱。 |
| V051-978642d-1 | High | 已修 `9c0f20c0`、`2633e368`、`de56290f` | 0 | 同一結構缺口已收斂。 |
| V051-643d684-1 | High | 已修 `2633e368`、`de56290f` | 0 | 重產稽核表待核對為 0。 |
| V051-470874f-1 | High | 已修 `9c0f20c0`、`2633e368` | 0 | helper 各欄保留精確比較；不宣稱須附理由。 |
| V051-b136ac6-1 | High | 已修 `9c0f20c0`、`2633e368`、`de56290f` | 0 | 原同源比較清單已消除。 |
| V051-33f1e9b-1 | High | 已修 `debcfd8f` | 0 | 實際 TX 與獨立預期保留。 |
| V051-debcfd8-1 | High | 已修 `9c0f20c0`、`2633e368`、`de56290f` | 0 | 124 個呼叫的結構問題已修；本輪驗收交付缺項另列 B-1。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1．E 前改為刺激前真實觀測 | 完成 `2633e368` | 原常數改讀 `prompt_evidence_literal_for_test()`；預期獨立保留。146 helper 另拆出獨立的預期參數。 |
| 2．071.03～06 真實 session | 完成 `2633e368` | 明確出口改傳 `state_of(&h)`，預期維持 `READY`；相關定向節點通過。 |
| 3．098／099 兩個呼叫 | 完成 `2633e368` | [command_exec.rs:4328](crates/sw-core/tests/command_exec.rs:4328) 分別保存兩筆命令刺激前的 E；定向測試通過。 |
| 4．61 個純單元子例明確不宣稱 | 完成 `9c0f20c0`、`de56290f` | helper 改用 `NotClaimed(reason)`，情況表同步；原單元精確斷言保留。 |
| 5．重產稽核表並維持非零退出 | 完成 `de56290f` 對應產物 | 本人於記憶體重產：435 子例／435 helper／61 同時逐欄／待核對 0／同源比較 0，與[交付表](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h2-field-audit.md:1)逐位元組一致；注入同源比較後 exit 1。 |
| 6．本輪驗收及 tee log | **部分完成** | 最終 SHA 的 contracts、lock、policy log 已存在且通過；未找到最終完整 sw-core 與修後 command_exec 4×3 驗收 log，見 B-1。 |
| 7．範圍外失敗的起點對照及回報 | **部分完成** | 起點 4×3 已完成，指定三節點各 12/12 通過；缺修後對照與差異回報，見 B-1。 |
| 禁止事項 | 完成 `de56290f` | 未改產品、契約或鎖檔；未刪除或改名測試節點，既有實質斷言保留。 |

本人執行兩組定向選取，合計 **156 passed、0 failed**。未跑完整 pytest、完整 Rust suite、Docker 或 bundle；使用指定 Cargo 目錄。這些定向結果不能替代第 6 項完整驗收。

## B 新發現

### V051-de56290-1 [High] — 本輪驗收與對照交付未完成

**同類：否。**這是驗收交付缺項，不是新增產品行為缺陷。

**位置：**[實作者回報:1](~/b-log/rust-refactor/exec/v051/r2f2/r2f2-h2k/round-1.last:1)、[brief:15](~/b-log/rust-refactor/exec/v051/r2f2/brief-r2f2-h2k.md:15)。

**違反規則：**brief「要做的事」第 6、7 項，以及本次完整性核對的 scope 規則。

目前交付證據缺少：

- 最終測試檔 SHA `b406230e…` 對應的完整 sw-core 零失敗驗收 log。
- 修後 command_exec 同時四份、連跑三輪的 log，以及本項節點零失敗統計。
- 三個指定範圍外節點的對照結論。起點實測三者均為 12/12 通過，不能據此認定前輪紅燈已證明是起點問題。

[起點摘要](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h2k-logs/base-4x3-summary.log:1)雖有兩份 binary 失敗，但失敗的是另外兩個 `i309_*` 節點。實作者回報只有「等待非 Cargo 門檻檢查完成中」，沒有將上述缺項列入 SPEC-GAPS 並附理由。

**確切修法：**補交綁定最終 commit／測試 SHA 的完整 sw-core 與修後 4×3 tee log，列出本項節點結果；將指定三節點與起點逐一對照並回報差異。無法完成的項目須明列 SPEC-GAPS、原因及 `REMAINING`，不得沿用前輪結果充作本輪驗收。

本輪程式差異未發現其他新缺陷。

## 既有碼待辦（不計入結論）

起點 `debcfd8f` 的 4×3 各出現一次：

- `i309_terminal_snapshot_waits_for_rx_publication`
- `i309_zero_quiet_window_excludes_same_time_rx_issued_after_terminal_snapshot`

兩者已有起點失敗證據，本輪不歸因於修正。其餘前輪待辦維持原登記。

## 對裁決的異議（不計入結論）

無。

未修改任何原始碼或文件；審查工作樹保持乾淨。

結論：需修正