---
type: feat
scope: stage3
---

Stage 3 D-PR1b：L2（TestPilot `serialwrap_regression`）與 L3（`python -m realhw`）suite adapter 依凍結的案例處置表選案（機制設計 DP-6、DP-10）。

兩個 adapter 在任何檢查、寫檔與外部命令之前算出本側要交給引擎的案（`execution_plan` 的結果與本 runner 分到的案取交集；共用邏輯在 `tools/stage3/suites/l23_common.py`）。本側不跑的案在預設地點寫 v2 NA 紀錄，寫入失敗時本側 INFRA；本側一案都不跑時不呼叫引擎、不做引擎前檢查與監管探測。處置表已凍結但讀不到、SHA 不符或不合規時本側 INFRA，不退回沒有處置表的行為。沒有凍結處置表、或本出口全為 FULL 時行為不變。

L3 在處置表拿掉部分案、且剩下的集合不等於 tier 選案時（擁有者 2026-12-19 裁決 (a)），依 tier 順序逐案 `--only`：監管檢查與寫 config 只做一次，整段共用 suite 期限；單一案的啟動失敗、逾時、preflight 拒跑或報告不可核對只讓本側 INFRA，其餘案照常執行，可核對的 FAIL 不遺失。各案原始報告保存在 `realhw/cases/<id>/`，`realhw/report.json` 由它們合成（`merged` 記 `stage3-l3-merged.v1` 與各原始報告的 SHA256，缺報告的案不補列）；每次呼叫各一筆身分列，`realhw-run.json` 的 `runs` 陣列記每一次呼叫。

L2 與 L3（含單次執行與逐案執行）的引擎逾時後，現存報告照常核對：可核對的 FAIL 保留並使本側 FAIL，逾時的非 FAIL 不當成有效結果。

比較器讀 L2／L3 的 NA 紀錄與改接合成檔屬 T6-2；本側集合為空時的身分核對屬 D-PR3。
