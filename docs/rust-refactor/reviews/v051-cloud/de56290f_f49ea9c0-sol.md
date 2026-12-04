## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-de56290-1 | High | 已修 `de56290f` | 0 | 相關產品、測試與 case-map 本輪未變；SHA 與前輪證據一致。重新加總既有 sw-core log：2325 passed、0 failed、1 ignored；稽核為 435 子例、待核對及同源比較皆 0。 |

## C 完整性核對

增量只有 `f49ea9c0`，無 merge commit。

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1. README 中英對稱更新 | 完成 `f49ea9c0` | 兩段均涵蓋 heuristic、符號 suffix、WAL 查證與已知限制，內容一致。 |
| 2. 完成規則與例子 | 完成 `f49ea9c0` | 優先序及五類例子符合現行裁決；未預寫 h4。META 欄位與契約一致。 |
| 3. release 文件 | 完成 `f49ea9c0` | 已記錄 BC-22 限制及 Windows／實體 UART 證據邊界。 |
| 4. 實機回歸案例及 family 對照 | 完成 `f49ea9c0`（有正確性缺陷，見 B） | 案例已接入自動載入，掛 294／262／271，保存逐筆結果及 WAL 頁面；實機未執行。 |
| 5. coverage 與既有 fragment | 完成 `f49ea9c0` | 新案例標示實機阻擋原因；fragment 已更新，未改凍結鎖。 |

本次實跑：回歸框架 **33 passed**；案例原有成功／失敗模擬通過；contracts check、`regen_lock.py --check` 通過。pytest 使用 `--noconftest` 避免正式 daemon 探測，因此不包含 live guard 驗證。

Policy 為 **24 pass、1 fail、2 warn**：R-07 仍因既有版本／tag 不符失敗，實作者已回報；R-18 通過，R-22 無新增警告。

## B 新發現

**V051-f49ea9c-1 [Medium]** [regression/serialwrap_regression/cases/f01_prompt_cwd.py:71](regression/serialwrap_regression/cases/f01_prompt_cwd.py:71) — **同類：否；違反 h3 第 4 項「恢復原 cwd」。**

`.strip()` 會刪除合法目錄名稱尾端的空白或 tab，還原及第 102 行驗證因此使用錯誤路徑。例如原 cwd 為 `'/home/bench '`，且 `/home/bench` 也存在，案例會恢復到 `/home/bench` 並回報 **PASS**。以現有模擬器增加尾端空白及 tab，兩者均重現此錯誤。

確切修法：保留 cwd 的有效空白，依 stdout 契約處理行結尾，對還原結果做精確比較；補驗尾端空白／tab、去尾後目錄存在／不存在，以及切換成功／失敗後的還原路徑。

## 既有碼待辦（不計入結論）

- R-07 版本／tag 對齊仍待處理。
- 前輪四個 `i309`／`wp56` 失敗及實作者回報的 ACL workspace 失敗，本輪未修改相關程式，未重跑或重新歸因。
- 實體 UART 與 Windows 原生證據仍為 BLOCKED-OWNER。

## 對裁決的異議（不計入結論）

無。

全程未修改檔案，工作樹維持乾淨；未跑完整 pytest、Docker／bundle 測試或接觸正式 daemon、實體 UART。

結論：需修正