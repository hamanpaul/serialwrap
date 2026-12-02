---
type: feat
scope: stage3
---

交付 Stage 3 T6-1 的 L1.5 Sequential A/B 執行器：依凍結 manifest 順序執行 A、B 與預先設定的複驗輪，逐側核對凍結內容、artifact 身分、實例新鮮度及 UART 釋放；任一 abort 停止後續側別，並在可寫輸出目錄寫出 ab-report。已核實的 B 側產品 FAIL 與安全違規會在釋放失敗、比較器錯誤或中斷時保留。

本次只做 T6-1。L2／L3 在任何命令前以 `HARNESS_SUITE_INFRA_ERROR` fail closed，並於 5B-3 交付後由 T6-2 移除防線、補上其執行序；長跑分支及 T15 交接第 2、3 個測試也屬 T6-2。測試專用 fixture 以 Git 快照、凍結輸入 patch 與 fixture-small 分母驗證 runner；產品路徑不縮小必要案例集合。

依 2026-12-02 編排者裁決落實：harness 身分檢查透過 `_harness_identity`，POSIX 拒絕 root、CAP_SYS_ADMIN 與無法讀取的身分資料；身分通過後只取一次 `not_before`，`tool_revision` 只取一次並固定傳給每次凍結驗證；每側獨立收集已核實 FAIL，釋放檢查錯誤合成未釋放結果，abort 停止全 run，KeyboardInterrupt 完成收尾、寫報告後重拋。l2／l3 的層別防線在身分檢查前執行；非長跑不載入、不讀取或建立 OD-09 帳本與檢查點。

新增 `ab_diff.collect_side_findings` 以支援 T6 在沒有另一側報告或比較器失敗時依 T7 規則收集單側證據；它重用既有 loader 與 FAIL／安全判定，不改動 `diff_l15` 語意，因此同步修改 T7B 模組與測試。收集記錄可附 `round` 與相對 `out_dir` 的 `report_ref`，`side` 維持小寫。

ab-report 新增或補齊 `required_cases_sha256`、`stage3_context`、`files`、`harness_identity`、`not_before` 與 run 層級 `notes`；每側加入 `round`，L1.5 的 `clean_violations` 改名為 `instance_fresh_violations`。`product_failures` 與 `unverified_failures` 記錄 `round`、`report_ref`；另記錄 `safety_findings`，方便定位原始報告。

第 1 輪審查修正：比較階段中斷前已核實的產品 FAIL 與安全違規仍優先；側別身分驗證未成功時，逐案 FAIL 只留在未驗證診斷；T7 判出的可信差異失敗也登錄於頂層 `product_failures`。輸出報告在判定 verdict 前核實候選 context 複本及已執行側別的 `endpoints.json`，必要附件缺漏、非一般檔、無法雜湊或遍歷錯誤會 fail closed。

第 2 輪審查修正：輸出目錄建立後的 context 複製、執行、附件列冊及報告寫入共用單一收尾出口；列冊或收尾中斷仍盡力寫報告並重拋，已核實產品／安全 FAIL 優先保留。目錄或檔案類型、可存取性、路徑範圍及雜湊無法確認時均標記列冊不完整，無既有 FAIL 時回報 `HARNESS_SUITE_INFRA_ERROR`；僅刻意排除的執行器 `ab-report.json` 不影響原始證據完整性。

第 3 輪審查修正：報告組裝與原子寫入首次遇到非一般例外時，使用相同已合併結果重試一次，成功後仍重拋原例外；已核實產品 FAIL 與安全違規維持 FAIL，無 FAIL 的 `KeyboardInterrupt` 記為 ABORTED。主執行區例外優先於收尾例外，`SystemExit.code` 與例外型別保持不變。報告最多嘗試兩次；第二次仍失敗時停止重試，若檔案系統或報告組裝持續失敗，最終報告可能無法產生，此為已知限制。

第 4 輪審查修正：收尾 `KeyboardInterrupt`（ABORTED）與其他非一般例外（INFRA_ERROR）均作為候選結果，和既有合併結果依 `FAIL > BASELINE_INVALID > INFRA_ERROR > ABORTED > PASS` 合併，保留優先序勝出結果的 reason_code。主執行區的輪次／預設結果也改由同一合併規則處理；例外重拋仍保留原物件。

第 5 輪審查修正：B 側身分核實後立即以來源鍵去重並保全單側結果，非一般例外時仍完成釋放與清理後原樣重拋；主執行中斷、列冊 INFRA 與已核實 FAIL 獨立依 verdict 優先序合併。

第 6 輪審查修正：單側收集重試保留並傳遞非一般例外、停止後續側別與輪次；manifest 載入失敗不重讀，報告首次遇到任何例外均重試一次並合併 INFRA 候選。

第 7 輪審查修正：每個側別 abort、收集／釋放／清理／漂移故障都形成獨立候選，並依 verdict 優先序合併；主執行與收尾共用依發生順序排列的非一般例外紀錄，結果合併中斷也會盡力寫報告後重拋最先發生的原例外。

依 sol 設計重寫 T6-1 事件模型：所有可觀測結果追加到單一序列，由純事件 reducer 決定全域 verdict/reason；報告加入 schema v2 事件與勝出序號，out_dir 改採 ALLOCATED/SECURED 安全邊界。

SPEC-GAP：Windows harness 身分檢查記 `checked: false`，是否拒絕管理員權杖待評估，評估範圍包含以系統管理員權限啟動的 WSL interop Windows 程序；L1.5 bridge runner 未提供 `daemon_status_version`，報告記 null 並註記未觀測；5B-2 合併前 contract-blackbox 必要案例尚無 runner，Step 4 彩排會 fail closed 並回報 INFRA_ERROR。
