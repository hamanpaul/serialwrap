> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。

## B 新發現

**STAGE3-0bdcffa-1 [High]** — [tools/stage3/ab_diff.py:3423](tools/stage3/ab_diff.py:3423)：U-27 判定只接在 A/B 配對迴圈，A 側 NA 的案例會漏掉 B 側格式違反。

- **具體失敗情境**：案例 `p7-invariants-login-bytes-not-interleaved-with-agent-or-human`，A 提供合法 NA 紀錄；B 的已核實 `log tail-raw` 觀測包含 `mono_ts_ns=-1`，其餘 WAL 完整性、來源與逐案 verdict 均合法。
- **預期／實際**：依 U-27，B 應記產品 FAIL；實測卻得到 `ok=true`、兩側完整性問題皆空、`product_failures=[]`，`combine` 回 **PASS**。同樣的 B 輸出放入一般配對案例，則正確回 FAIL。
- **原因**：NA 案在第 3381–3386 行直接跳過；`_check_tail_raw_records` 雖記下違反，後續 `_mono_format_findings` 沒有執行。
- **確切修法**：將 U-27 判定移至逐側、逐個已執行 run 的收集階段，不依賴 A/B 配對；保留來源核實條件與 A／B 不同處置。補上「A 合法 NA、B 非法 mono」回歸測試，要求產品 FAIL。

**STAGE3-0bdcffa-2 [Medium]** — [contracts/ab_normalization.yaml:109](contracts/ab_normalization.yaml:109)：啟用具名清單時，現有 adapter／替身尚未提供相符證據，造成既有整合測試回歸。

- **具體失敗情境**：執行 `tests/test_stage3_suites_blackbox.py::test_all_runner_reports_match_frozen_required_set`。兩側 adapter 均回 PASS、必要案例集合完整，但比較器回報 `listed not-applicable case executed` 與 `verdict-only case has cli observations`，使第 1086 行的 `result["ok"] is True` 失敗。
- **基準核對**：在記憶體載入 `55678f4f` 的比較器與規則，使用未變更的同一整合測試及 adapter，結果 **1 passed**；HEAD 則失敗。不是既有失敗。
- **確切修法**：將 N3 的 NA 產生路徑與符合零觀測語意的替身一併整合，保留現有分母及斷言，再重跑此測試。若交付邊界不允許，須等相依變更就緒，不能將目前候選視為可獨立合併；所附裁決沒有豁免這項新失敗。

驗證：本輪僅 `0bdcffa0` 一筆提交，無 merge commit。三個目標測試檔加上述整合案例，實跑 **640 passed、1 failed，25.33 秒**；另完成基準對照與 U-27 定向探針。使用 `--noconftest`，停用 bytecode 與 pytest cache；未跑完整 pytest、Docker、bundle 或 Cargo。工作樹保持乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正