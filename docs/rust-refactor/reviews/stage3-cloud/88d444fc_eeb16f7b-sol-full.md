## A 前輪 finding 核對

無。

## B 新發現

**STAGE3-eeb16f7-1 [Medium]** [tools/stage3/ab_verdict.py:1080](tools/stage3/ab_verdict.py:1080) — 未啟用新檢查仍改變輸出格式，違反清單第 (3) 項「逐欄位不變」。

具體情境：兩側報告都是 `{"results":[{"id":"x","verdict":"PASS"}]}`，必要集合為 `{"x"}`，呼叫時省略 `reject_unrequested`。預期回傳字典與 base 相同；實際無條件新增 `"unverified_failures":[]`，因此與基準字典的完整相等比較失敗。既有欄位值與 PASS 判定未變，但輸出格式不相同。

確切修法：僅在 `reject_unrequested=True` 時加入此鍵，並補上預設呼叫與 base 輸出完整相等的回歸斷言。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

指定測試皆依序單行程執行，使用 `nice -n 10`、移除 PATH 的 `/mnt/*`，保留 conftest。各檔最後一行結果：

- `tests/test_stage3_l23_compare.py`：`47 passed in 27.72s`
- `tests/test_stage3_ab_verdict.py`：`263 passed in 13.57s`
- `tests/test_stage3_suites_l23.py`：`100 passed in 256.23s (0:04:16)`

未修改檔案；工作樹乾淨，`git diff --check` 通過。

結論：需修正