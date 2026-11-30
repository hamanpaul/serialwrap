---
type: feat
scope: stage3
---
新增 Stage 3 OD-09 凍結結果的唯讀消費端 `tools/stage3/od09_consume.py`（plan 10 Task 15，OD-113 移植驗收）。導出結果前，先以原始 bytes 核對凍結報告：artifact path 與 SHA 必須符合 Stage 0 `S0-OD09-DEFERRED-FROZEN`；再依序核對 acceptance SHA、凍結欄位，以及候選長跑的最早開跑時刻。最後由 P2 `check_frozen_before` 推導結果，不手寫 PASS。

P2 `realhw/acceptance/od09_freeze.py` 同步調整如下：

- **候選清單**：只保留 Stage 1B 與 2.4。兩個舊 S3 長跑 ID 只保留歷史讀取，不得新登記。
- **帳本檢查點**：檢查點涵蓋整本帳本，內容為 SHA-256 加筆數。新增一次性 `init-candidate-ledger`；日常 `register-candidate` 接受檢查點檔，或沿用明確的 SHA／筆數，兩者擇一。帳本追加後會 fsync，再以同目錄的 `O_EXCL` 暫存檔原子更新檢查點。
- **共用解析器**：registration 與 consumer 共用同一個唯讀解析器。以下一律拒收：缺檔、截短、替換、錯帳本、錯檢查點、重複 `run_id`、新登記不含時區。舊帳本中無時區的時間，依 P2 舊語意視為 UTC，原始 bytes 不變。
- **路徑規則**：帳本、sidecar 鎖、檢查點、暫存檔各用專用後綴，彼此分開。開啟時不跟隨連結，並在取鎖後核對檔案身分；遇到符號連結、硬連結、reparse point，或操作期間被替換，一律拒收。
- **合作併發**：取鎖前若檢查點被合法前進，會在上限內重讀；等鎖期間帳本 inode 不得改變，檢查點只能前進。Windows 替換檢查點時若遇到共享衝突，也會在上限內重試；重試用完就回報新檢查點，改走人工復原程序。

帳本威脅模型已由編排者依 OD-112 追認，記錄在 plan 10 §0.4 契約 2、模組 docstring，以及 `procedures/od09-deferred-freeze.md`。範圍內要防的是合作呼叫併發、意外損壞、設定錯誤造成的別名，以及崩潰窗口。「有目錄寫入權、主動製造競態的攻擊者」列為已知限制，對應防線是 checkout 外可信 run context 中的檢查點、T14 index 只增，以及 hosted 端重驗。

交接給 T6 與 T14B 的事項，已寫入 plan 10 各 Task 的「T15 交接」：run context 要在 checkout 外固定帳本與檢查點；T14B ingest 必須與 T15 使用同一份檢查點，以及同一個 Stage 0 報告 SHA。
