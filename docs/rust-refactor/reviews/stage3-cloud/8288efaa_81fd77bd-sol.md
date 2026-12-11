> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。

## B 新發現

1. **STAGE3-81fd77b-1 [Medium]** [tests/contract_blackbox/slice21/harness.py:225](tests/contract_blackbox/slice21/harness.py:225) — **預設觀測涵蓋次數不固定的間接呼叫，產生假的 A/B 差異。**

   必要案例 `sc16-console-line-reject-log` 在 `test_console_pty.py:254` 每次 PTY 寫入後經 `_consoles(d)` 呼叫 `sw()`；本輪新增觀測後，這些呼叫全部入列。替身實跑原測試函式：每次寫入上限分別為 4096／2048 bytes，兩次均通過原斷言，卻產生 **6／10 筆觀測**；現有比較器回報 **4 筆 `call_count` 差異**。合法短寫因此被誤認為產品差異。

   **確切修法：**讓 `_consoles` 傳遞明確的 `observe` 參數，在寫入迴圈的診斷呼叫指定 `observe=False`，保留固定位置的觀測及全部原斷言；補上不同短寫分段仍產生相同觀測序列的回歸測試。同步檢查 `P7Rig.cli` 等間接包裝，讓輪詢呼叫可以明確排除。

2. **STAGE3-81fd77b-2 [Medium]** [tools/stage3/suites/contract_blackbox.py:52](tools/stage3/suites/contract_blackbox.py:52) — **必要凍結清單漏掉實際執行依賴，無法保證測試工具對應指定 commit。**

   `tests/conftest.py` 載入 `tests/ab_env.py`，報告 plugin 載入 `tests/resource_report.py`，但兩者均未被清單涵蓋。以目前要求的最小 `m.tools` 呼叫 `_missing_frozen_code()`，實測回傳 `[]`。若 checkout 中的 `ab_env.py` 換成另一版、改變 `AB_ENV` 的 artifact 選擇，既有宣告的摘要完全不變；T3 也只核對已宣告的工具，無法拒絕這項偏離 `tool_revision` 的執行依賴。

   **確切修法：**補齊實際載入的 repo 依賴，包括上述兩檔及 `tests/windows_home_snapshot.py`，同步正式 manifest 產生端；新增缺少宣告及內容偏離凍結 revision 時、必須在 pytest 啟動前拒絕的測試。實作者列為 SPEC-GAP 並不構成豁免裁決。

驗證：逐一核對四個 commit；定向測試 **112 passed、2 deselected**，約 3 分 24 秒。為避免 production 探測，停用根 conftest 並排除兩項載入實際 conftest 的測試。未執行完整 pytest、Cargo、Docker 或 bundle 測試；工作樹維持乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正