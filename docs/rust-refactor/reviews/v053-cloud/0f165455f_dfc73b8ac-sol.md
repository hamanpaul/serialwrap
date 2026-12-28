> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-0f16545-1 | High | 已修 `dfc73b8ac` | 0 | BC-44 現在驗證原始 B 快照後才移除 `session`。N-01 的兩筆真實拒絕快照均通過驗證；逐一移除必填欄位的定向測試均保留差異，包含前輪的 `device_by_id` 反例。 |
| V053-0f16545-2 | High | 已修 `dfc73b8ac` | 0 | BC-43 已擋下 `not-a-timestamp`、不存在的日期與缺時區的值。新驗證器在 Python 3.10 誤拒合法值，另列 B-2。 |
| V053-0f16545-3 | Medium | 已修 `dfc73b8ac` | 0 | 九個具名 `console-detach` 案在 op 與模板相同、兩側動態 `client_id` 不同時可套用豁免。更換 selector、固定參數、模板或差異方向的反例均保留差異。 |
| V053-0f16545-4 | Medium | 已修 `dfc73b8ac` | 0 | 前輪的兩個誤報已消除。追加 L1 節點、追加處置列均通過，移除舊 L1 節點或更改 selector 會失敗。本輪改寫時漏掉其他現行鎖的保護，另列 B-1。 |
| V053-0f16545-5 | Low | 未修 | 1 | 對照表仍漏列 `hk-01` 結尾的 `idle_for_ms` 實測方向（A 1814 ms、B 469 ms），BC-46 仍將執行 `file push` 的 `s24-xfer-echo-stall` 列為 pull 時限候選。此項留在 low-backlog。 |

## B 新發現

1. **規則是否過寬：A/B 值豁免未見新增誤放，但凍結鎖的回歸斷言被削弱。** 從 Stage 3 鎖移除既有必要案例後，本輪兩支基準測試仍通過，詳見 B-1。
2. **對照表是否漏項：是。** 前輪第 5 項仍在，本輪兩筆提交都未修改對照表。
3. **12-22 核可範圍是否擴大：未見擴大。** 動態 client ID 的例外限於已配對的 detach 呼叫。時間驗證有一處反向偏差，在支援的 Python 3.10 上縮小了合法值範圍，詳見 B-2。

已逐筆檢視 `a8473c61e` 與 `dfc73b8ac`，區間內沒有 merge commit。唯一變動的 Python 測試檔已整檔實跑。

| 實際測試命令 | 最後一行 |
|---|---|
| `~/b-log/rust-refactor/exec/v053/bin/light-slot python3 -m pytest -p no:cacheprovider -q tests/test_stage3_rules_053.py` | `237 passed in 3.67s` |

`python3 -m tools.contracts check` 回傳 `ok=true`、0 findings。`python3 -m policy_check --repo .` 為 0 fail、2 warn。審查結束時工作樹乾淨。**指定模型簽核尚缺**：本次透過 pi 呼叫 `gpt-6.2-astra` 與 `claude-fable-5-2`，兩個 API 均因額度不足拒絕請求。以下為 Codex 的唯讀審查結果。

**V053-dfc73b8-1 [High]** `tests/test_stage3_rules_053.py:242` — 現行鎖的永久檢查只讀 `l1_required.lock.json`，其他三把鎖只比對兩個歷史提交。我在記憶體中從現行 Stage 3 鎖的 `S3-L15-RELEASE-AB-LINUX/linux` 移除 `l15-reject-zero-tx`，直接執行本輪兩支基準測試，兩支都通過。前版會在鎖內容改變時失敗。這證實本項回歸斷言失去對既有出口案例的保護；未實跑完整出口 driver。修法是對現行 `stage3_required_cases`、`cases`、`p4_required` 各按鎖的契約驗證舊成員與受保護屬性，接受合法追加，並將上述移除案例納入反例。[現行 L1 檢查](tests/test_stage3_rules_053.py:242) · [歷史鎖比對](tests/test_stage3_rules_053.py:257)

**V053-dfc73b8-2 [Medium]** `tools/stage3/session_snapshot.py:198` — 同一個合法時間戳會因執行比較器的 Python 版本而得到不同判定。我在 3.10.19 與 3.12.3 直接呼叫 `valid_date_time`，輸入本輪正例 `2026-12-22T08:00:00.123456789+08:00`，結果依序為 `False`、`True`；一位小數的 `.1Z` 亦同。Stage 3 計畫支援 Python 3.10+，因此核可的 BC-43 `null → 時間戳` 在 3.10 會誤報，含該值的完整 BC-44 快照也無法套用豁免。修法是保留現有格式檢查，通過後只以不含小數秒的年月日時分秒驗證日曆與時間範圍，並在 3.10 與 3.12 共跑相同正反例。[時間解析](tools/stage3/session_snapshot.py:198) · [Stage 3 支援版本](docs/rust-refactor/plans/10-stage3-canary.md:20)

**V053-dfc73b8-3 [Medium]** `tests/test_stage3_rules_053.py:257` — 固定提交的稽核仍從**目前工作樹**列舉鎖檔。日後新增 `tests/acceptance/future.lock.json`，即使兩個歷史提交完全不動，測試也會對該路徑執行 `git show`；實查 `9ef1a8c47` 回傳 128，原因是該提交沒有此路徑。修法是用 `git ls-tree` 分別取得兩個固定提交的鎖檔清單，先比清單，再逐檔比 blob。如此也能查出兩個提交間新增或刪除的鎖。[歷史稽核的列舉入口](tests/test_stage3_rules_053.py:257)

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正