---
type: feat
scope: stage3
---
移植 OD-113 的 Stage 3 OD-09 凍結結果唯讀消費端，核對既有 freeze 報告、acceptance SHA、凍結來源欄位與候選長跑最早開跑時刻；由 P2 `check_frozen_before` 推導結果，不手寫 PASS。候選清單收斂為 Stage 1B 與 2.4，兩個舊 S3 長跑 ID 僅保留歷史讀取，不再允許新登記。P2 registration 與 Stage 3 consumer 共用唯讀 ledger 解析器，核對涵蓋整本帳本的 SHA-256／筆數檢查點並拒絕重複 `run_id`；registration 在鎖內驗證後以 bytes append、flush、fsync，成功回傳新檢查點，CLI 以 `ledger_checkpoint: {sha256, records}` 輸出。不存在的 ledger、未確認尾段、截短、替換、錯帳本及缺檢查點均拒收。現行 runbook 改為在 checkout 外固定位置初始化 OD-109 完整歷史並保存每次更新後的檢查點；兩份歷史計畫僅加上現行程序取代註記。交接 T6 與 T14B：由 manifest 或 run context 傳入相同的最新檢查點與正式帳本路徑；T15 不指定正式帳本位置，也不在 checkout 內建立正式帳本。
