> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| STAGE3-81fd77b-1 | Medium | 已修 `98c11bbf` | 0 | 替身重播原 sc16 測試：4096／2048 bytes 短寫在修前產生 6／10 筆觀測，修後為 1／1 筆；原斷言保留，間接包裝已傳遞 `observe`。 |
| STAGE3-81fd77b-2 | Medium | 未修 | 1 | `1c50cbca` 已補入點名的三檔，但[必要凍結集合](tools/stage3/suites/contract_blackbox.py:53)仍明確排除實際執行的 bundle 建置腳本，沒有豁免裁決。 |

第 2 項的具體反例：必要案 `s24-upd-rollback-cross-stage` 的 fixture 會[執行 checkout 的 `mkbundle.sh`](tests/contract_blackbox/test_s24_update_rollback.py:171)。隔離替身測試固定原 revision，只宣告目前必要集合，再把該腳本由 `exit 0` 改成 `exit 1`，`_missing_frozen_code()` 與 T3 `verify_frozen()` 仍都回傳 `[]`。預期應於 pytest 啟動前拒絕工具版本偏離，實際卻容許變更後的腳本進入測試流程。

**確切修法：**將此執行鏈的建置腳本及遞移工具依賴納入必要凍結集合，同步 manifest 產生端；補上固定原 revision、腳本內容偏離時必須拒絕的回歸測試。

## B 新發現

1. **STAGE3-98c11bb-1 [Medium]** [test_p7_latency_noise.py:604](tests/contract_blackbox/test_p7_latency_noise.py:604) — **排除唯一 CLI 觀測後，必要案即使通過也無法完成 A/B 比較。**

   `p7-latency-noise-login-with-delay-and-noise` 的唯一 CLI 呼叫現在一律 `observe=False`。以首次取樣即 READY 的記憶體替身執行原測試，修前、修後均通過全部原斷言，但觀測由 **1 筆變為 0 筆**。現行 [T7B 比較器](tools/stage3/ab_diff.py:772)會無條件記錄 `missing required observation: cli_observations[0]`；因此兩側皆通過仍被判完整性不足。本案尚無具名豁免裁決。

   **確切修法：**保留輪詢排除，補齊此案經核准的具名 `verdict_only` 契約與 T7B 接線，以可核驗的原始測試結果判定。新增此案例的產生端→比較器回歸：兩側 passed 可比較、單側 failed 保留 FAIL、未列名案例的空觀測仍拒收。

驗證：定向測試 **111 passed，5 分 35 秒**；另完成上述反例與 11 個既有測試檔的 AST 對照，確認除 `observe` 外未改斷言。停用根 conftest；未跑完整 pytest、Cargo、Docker 或 bundle，未接觸 production。HEAD 為 `98c11bbf`，工作樹乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正