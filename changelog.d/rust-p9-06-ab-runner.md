---
type: feat
scope: stage3
---

交付 Stage 3 T6-1 的 L1.5 Sequential A/B 執行器 `tools/stage3/ab_runner.py`：依凍結 manifest 的順序執行 A、B 與預先設定的複驗輪，逐側核對凍結內容、artifact 身分、實例新鮮度、UART 釋放與清理後 tree 不變；任一 abort 停止後續側別與複驗輪，並在可寫的輸出目錄寫出 `ab-report.json`。本次只做 T6-1：L2／L3 在任何命令之前以 `HARNESS_SUITE_INFRA_ERROR` fail closed，並於 5B-3 交付後由 T6-2 移除防線、補上其執行序、長跑分支與 T15 交接的其餘測試。

行為語意：

- **out_dir 防線**：已存在或位於 repo_root 內即拒絕（`HARNESS_MANIFEST_INVALID`）；POSIX 以 0700 建立，並分 ALLOCATED／SECURED 兩段安全邊界，確認安全前不寫入 context、報告或原始附件。
- **harness 身分**：任何命令之前檢查；POSIX 拒絕 root、CAP_SYS_ADMIN 與無法讀取的身分資料。Windows 記 `checked: false`（SPEC-GAP，是否拒絕管理員權杖待評估，範圍含以系統管理員權限啟動的 WSL interop Windows 程序）。`not_before` 只取一次、`tool_revision` 只取一次並固定傳給每次凍結驗證。l2／l3 的層別防線在身分檢查前執行；非長跑不載入、不讀取或建立 OD-09 帳本與檢查點。
- **事件模型**：所有可觀測結果追加到單一、只追加的事件序列，由純事件 reducer 依 `FAIL > BASELINE_INVALID > INFRA_ERROR > ABORTED > PASS` 決定全域 verdict 與 reason_code；側別、輪與 run 層結果都是這份紀錄的投影。報告為 schema v2，新增 `events` 與 `decision`（含勝出序號），事件只記型別與受控原因碼，不寫例外字串。
- **FAIL 保全**：身分已驗證側別的產品 FAIL 與安全違規，在後續的 abort、釋放失敗、比較器錯誤、報告收尾錯誤或中斷下，最終仍是 FAIL；身分驗證未成功的側別，其逐案 FAIL 只留在 `unverified_failures`。T7 判出的可信差異失敗也登錄於頂層 `product_failures`。
- **中斷語意**：`KeyboardInterrupt`、`SystemExit` 等非一般例外先入冊、再登記來源；依賴返回值與保存在同一敘述內擷取，保存之前被打斷就補做一次、保存之後不補做；已保存的違規或不完整結果不會被補做覆寫。收尾段（列冊、cleanup、結束時間）是有上限的重做迴圈，進入外部依賴之前的中斷不消耗外部呼叫；cleanup 外部最多呼叫 2 次，第二次只在第一次於返回值保存前被打斷，或以一般例外失敗後有例外使收尾段重做時發生。完成當側釋放與清理、寫出報告後，原樣重拋最先發生的原例外物件。
- **報告**：SECURED 之後必有報告；報告組裝與原子寫入最多嘗試 2 次；run notes 去重。除 `required_cases_sha256`、`stage3_context`、`files`、`harness_identity`、`not_before` 與 run 層級 `notes` 外，每側加入 `round`，L1.5 的 `clean_violations` 改名為 `instance_fresh_violations`；`product_failures`、`unverified_failures` 記 `round` 與相對 `out_dir` 的 `report_ref`，另記 `safety_findings`。輸出前核實候選 context 複本與已執行側別的 `endpoints.json`，必要附件缺漏、非一般檔、無法雜湊或遍歷錯誤時 fail closed。

T7B 變更：`ab_diff` 新增公開的 `collect_side_findings`，讓 T6 在沒有另一側報告或比較器失敗時，仍依 T7 同一套規則收集單側已驗證的產品 FAIL 與安全違規；它重用既有 loader 與判定函式，不改動 `diff_l15` 語意。收集記錄可附 `round` 與 `report_ref`，`side` 維持小寫。測試專用的 Git 快照、凍結輸入 patch 與 fixture-small 分母只存在於 `tests/fakes_suites.py` 的假 repo，產品路徑不縮小必要案例集合。

已知限制（PASS 證據必須同時有 PASS 報告與 `run_ab` 正常返回）：

1. 非一般例外在 except 第一個敘述之前到達時，原物件遺失，但結果不會是 PASS。
2. 報告 rename 之後才到的中斷，磁碟上可能留著 PASS 報告而 `run_ab` 拋出例外。
3. `jsonio` 未刪除暫存檔時留下 `ab-report.json.<隨機>.tmp`；報告本名只會是 INFRA 或不存在。
4. 同一敘述內的位元組碼時窗。
5. 驅動迴圈最外層回邊與離開點的第二個中斷會逸出 `run_ab`。
6. 報告兩次嘗試都在寫入前被中斷時沒有報告。
7. cleanup 第二次外部呼叫的成因（MY3）：若 `finish_owned` 在 cleanup 以一般例外失敗後，改讓其他段的例外逸出而重入共同出口，外部 cleanup 會多呼叫一次，現行測試判斷器不會攔下。此情形只在測試替身出現，正式的 `dut_state.cleanup_instance` 自行接住一般例外；即使出現，第一次失敗已記為 `INFRA_ERROR`，該輪不會判 PASS，多出的一次只刪除已比對過的暫存目錄。

SPEC-GAP：L1.5 bridge runner 未提供 `daemon_status_version`，報告記 null 並註記未觀測；5B-2 合併前 contract-blackbox 必要案例尚無 runner，Step 4 彩排會 fail closed 並回報 INFRA_ERROR。
