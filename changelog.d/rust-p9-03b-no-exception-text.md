---
type: fix
scope: stage3
---

Stage 3 小 PR「T5B／T3 回傳文字不含例外字串」（s3.md T6-1 第 11 輪裁決第 2 項與待辦）：T5B `SuiteRun.notes` 與 T3 `verify_frozen` 的違規字串不再寫入例外訊息、`HarnessError.detail`、絕對路徑或外部自由文字，只留固定模板與受控值。新增 `tools/stage3/safe_text.py`：`exception_label`（型別名稱，`HarnessError` 且 code 在原因碼登錄表者為 `HarnessError(<code>)`，格式與 T6-1 一致且絕不拋例外）、`token_label`、`option_label`（命令列參數只留選項名稱）、`name_label`、`path_label`（只有可攜 repo 相對路徑原樣保留，其餘 `<withheld>`）、`value_label`、`hex_label`。

`SuiteRun.notes`：`run_side`、`endpoints.json write failed`、func-test 結果檢查、bridge run 列舉、DUT reboot allowance、docker 查詢與檢查、frozen cases 載入、report 保存、func-test 啟動、L1.5 證據檢查、時鐘檢查、最外層 `l15 run` 等例外 sink 一律改為「前綴 + 例外標籤」；`rc`、`timed_out` 的非預期物件只記型別名稱；目錄項目名、suite 名、行程 comm、案例 id 經 token／name 規則，extra arg 只記選項名稱（`--name=value` 的 value 不印）。

`verify_frozen`：`manifest repo_root mismatch` 不再附兩個絕對路徑；manifest 本身、release manifest、bundle 元件、source-manifest 與 exit catalog 的 `file missing` 改為定位符或 repo 相對路徑；`trusted pair map invalid`、`required cases invalid` 改記 `HarnessError(<code>)`；T1 鎖驗證器的自由文字清單改為每個來源錯誤一筆 `lock validation error <i>`；`contract_revision mismatch` 的 git 輸出非十六進位時為 `<withheld>`；工具樹成員名與識別字經 `path_label`／`token_label`。冒號前的前綴、違規順序與筆數、判定結果（status、rc、空清單＝已凍結）不變；plan 10 第 3 步的違規格式同步更新並記錄改前與改後。

T6-1 的外洩測試同步改為零容忍（僅測試，不改 `tools/`）：`tests/test_stage3_ab_runner.py` 原把 T5B `SuiteRun.notes` 與 T3 `verify_frozen` 的四個來源列為允許出現的「已知來源」，現已修正，已知來源允許清單對真實產品報告一律為空；判斷函式本體不變，其偵測力改由合成允許清單的測試格守住；R11-02／R12-05／R13-06／R14-03 編號沿用。

這個 PR 合併前，任何 ab-report 都不得進入公開證據，也不得留存正式的實機 A/B 證據；合併後 5B-2 rebase 並沿用 `safe_text` 的標籤。SPEC-GAP：`release_check` 與 retirement 檢查的 `file missing: <絕對路徑>` 類字串不屬本項（非 `verify_frozen`／`SuiteRun.notes`），另列待辦。
