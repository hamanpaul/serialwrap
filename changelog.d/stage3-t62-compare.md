---
type: feat
scope: stage3
---

T6-2 前置：新增 L2／L3 的逐案比較、NA 紀錄判定與單側 FAIL 收集（T6-2 L2／L3 接線設計 §2.11，CP-1～CP-8）。目前只提供函式與測試，A/B 執行器尚未接上。

- **新模組 `tools/stage3/l23_compare.py`**：`compare_cases` 讀兩側的 `testpilot/report.json`（L2）或 `realhw/report.json`（L3），沿用既有的 L2 逐案計分，輸出可直接交給合併判定。報告讀不到、不是 JSON 物件時該側判不完整，不拋例外。
- **NA 紀錄**：比較器現在也讀 `regression`、`realhw` 的 run 目錄。缺紀錄、紀錄不合、處置規定不跑卻有結果、該跑的案出現紀錄，都讓該側判不完整；沒有凍結處置表時不接受任何 NA。讀不懂的紀錄檔不會被無聲略過。
- **單側收集**：`collect_side_findings` 在本側中止時保住引擎報告中的 FAIL；只有 suite 狀態是 FAIL 的必要案例列為已核實，其餘列為未核實。`source_ref` 與比較器相同，執行器的去重鍵可合併。
- `ab_verdict.compare_l2_reports` 新增選填參數 `not_applicable`；不傳時輸出與原本相同。L1.5 的差分輸出不變。
- L2／L3 正式比較遇到報告裡有不在必要集合的案例時，該側判不完整；B 側這些案例的 FAIL 只列為未核實，不成為產品 FAIL。通用的 `compare_l2_reports` 預設行為不變。
