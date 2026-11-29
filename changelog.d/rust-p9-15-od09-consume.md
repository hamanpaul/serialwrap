---
type: feat
scope: stage3
---
移植 OD-113 的 Stage 3 OD-09 凍結結果唯讀消費端，先以原始 bytes 核對 Stage 0 `S0-OD09-DEFERRED-FROZEN` 的 artifact path 與 SHA，再檢查 acceptance SHA、凍結來源欄位與候選長跑最早開跑時刻；由 P2 `check_frozen_before` 推導結果，不手寫 PASS。候選清單收斂為 Stage 1B 與 2.4，兩個舊 S3 長跑 ID 僅保留歷史讀取，不再允許新登記。P2 registration 與 Stage 3 consumer 共用唯讀 ledger 解析器，核對涵蓋整本帳本的 SHA-256／筆數檢查點、含時區時間並拒絕重複 `run_id`；registration 在鎖內驗證後以 bytes append、flush、fsync，檢查點模式再以同目錄暫存檔與原子替換更新 JSON 檢查點。新增一次性 `init-candidate-ledger`，以固定 OD-109 SHA／筆數驗證後排他建立帳本與初始檢查點；日常 registration 可用檢查點檔或舊明確 SHA／筆數介面。缺檔、未確認尾段、截短、替換、錯帳本、錯檢查點與重複 `run_id` 均拒收；新登記仍要求時區，舊帳本無時區時間依 P2 舊語意在記憶體中視為 UTC，並維持原始 bytes。registration 與 init 先將帳本路徑正規化後再建立共同 sidecar 鎖，checkpoint 路徑也會正規化；硬連結帳本由兩端拒收。現行 runbook 分為一次性初始化與日常登記，並記錄遺失帳本與追加後 checkpoint 更新前的人工復原步驟。交接 T6 與 T14B：由 manifest 或 run context 傳入相同的最新檢查點與正式帳本路徑；T15 不指定正式帳本位置，也不在 checkout 內建立正式帳本。T14B ingest 須以相同 Stage 0 來源核對凍結報告 SHA 與 artifact path。
