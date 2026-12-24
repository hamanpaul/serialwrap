---
type: change
scope: tests
---

0.5.3 測試決定性：Python 測試不再用短的實時上限等另一條執行緒。只改測試與測試替身，產品行為不變。

- 新增 `tests/wait_limits.py`：`EVENT_WAIT_S`（30 秒，外層安全網）、`GATE_HOLD_S`（300 秒，內層閘門）、`join_or_fail`、`join_reprobe_or_fail`、`wait_until`。機器忙時另一條執行緒一兩秒內排不到，不再被誤判成產品錯誤。
- 內層閘門（替身扣住、等主測試放行）一律長於外層等待，避免內層先逾時讓流程改走另一條路。
- 被外層等待包住的產品期限（drain、reboot recovery）在相關案例中一併拉長，只留直接路徑能讓斷言成立。
- `join` 之後補上存活檢查，卡住的執行緒不再悄悄放過。
- 上限本身是判準的地方保留短值並註明理由，能改成直接證明的（不等 nonce、不持鎖排空）改用呼叫紀錄斷言。
- 新增守門測試 `tests/test_wait_limits_guard.py`：`tests/` 內解析得到 3 秒以下的等待（含產品的 `wait_for_regex`／`wait_for_regex_from`、`subprocess` 的 `timeout=`、`range(a, b)` 次數輪詢）必須登記理由；`tests/contract_blackbox/` 在 Stage 3 凍結清單內，本次不修改，只逐檔記筆數。
