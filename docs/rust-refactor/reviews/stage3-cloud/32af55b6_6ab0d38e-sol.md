## A 前輪 finding 核對

依 brief 指向的重審報告補核：

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| STAGE3-32af55b-1 | High | 已修 `6ab0d38e` | 0 | 逾時後仍讀取報告；可核對的 FAIL、原始報告與量測身分均保留，並維持 FAIL 優先。 |

## B 新發現

| 審查清單 | 結果 |
|---|---|
| 1. 原 High／R9 | 通過。自行構造報告寫完後才回傳 timeout 的情境，A、B 兩側均保留 FAIL、合成來源 SHA、實際身分與逾時說明。 |
| 2. 其他三列、tier 與 L2 | 通過。PASS／SKIP 不併入逐案合成檔；不可核對及無報告均為 INFRA。tier／L2 的逾時非 FAIL 清空 `report_path`，沒有當成有效結果。共用期限耗盡仍保留既有 FAIL。 |
| 3. 紅燈與變更邊界 | 通過。`aca0e34c` 的逐案 FAIL、L3 tier、L2 均因實際得到 `INFRA_ERROR` 而紅。既有斷言未放寬；禁止修改清單相對 `d6dcdc83` 全部零 diff。 |
| 4. 指定實跑 | 兩檔均通過，正常載入 conftest，單行程依序執行。 |

NO FINDINGS。

已逐筆審查 `32af55b6..6ab0d38e` 的 `aca0e34c`、`6ab0d38e`，沒有 merge commit。關鍵接線為 [逐案讀取與合成篩選](tools/stage3/suites/l3_realhw.py:479)、[共用逾時判讀](tools/stage3/suites/l23_common.py:392) 與 [L2 呼叫路徑](tools/stage3/suites/l2_regression.py:288)。

測試複本由 `git archive` 建立：

- 修正後：`/tmp/swrev.Jvf6oj`，對應 `6ab0d38e`。
- 紅燈：`/tmp/swred.IV13Yl`，對應 `aca0e34c`。

PATH 已移除 `/mnt/*`，`TMPDIR=/tmp/sw.hpB9Ts`。實際執行命令：

```bash
heavy-slot serialwrap-dpr1b nice -n 10 env -u SERIALWRAP_LIVE_GATE PYTHONDONTWRITEBYTECODE=1 python3 -m pytest -p no:cacheprovider --basetemp /tmp/sw.hpB9Ts/b1 -q tests/test_stage3_suites_l23.py

heavy-slot serialwrap-dpr1b nice -n 10 env -u SERIALWRAP_LIVE_GATE PYTHONDONTWRITEBYTECODE=1 python3 -m pytest -p no:cacheprovider --basetemp /tmp/sw.hpB9Ts/b2 -q tests/test_stage3_suites_l23_endpoint_record.py

heavy-slot serialwrap-dpr1b nice -n 10 env -u SERIALWRAP_LIVE_GATE PYTHONDONTWRITEBYTECODE=1 python3 -m pytest -p no:cacheprovider --basetemp /tmp/sw.hpB9Ts/red -q tests/test_stage3_suites_l23.py::test_l3_subset_timeout_keeps_verified_fail tests/test_stage3_suites_l23.py::test_l23_tier_timeout_keeps_verified_fail
```

最後一行依序為：

```text
100 passed in 88.28s (0:01:28)
18 passed in 12.84s
5 failed, 1 passed in 6.41s
```

獨立情境另以同一 heavy-slot／env 前綴執行 `python3 -`，從 stdin 注入記憶體 pytest plugin，正常載入 conftest；未使用新增的 `timeout_after_report` 旗標。A、B 各驗 FAIL、PASS、SKIP、不合法 verdict、無報告，共十個情境，最後為 `1 passed in 4.70s`。初次因自建 A 側替身漏帶 Python argv 證據失敗，補齊輸入後通過，未改判定規則。

`git diff --check` 通過；HEAD 正確、原工作樹審查前後乾淨。未修改原工作樹檔案，未執行完整 pytest、cargo、docker、bundle 或真實引擎。本結論限本輪增量。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：可放行