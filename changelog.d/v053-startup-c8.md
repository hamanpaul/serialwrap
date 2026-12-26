---
type: perf
scope: cli
---
daemon 啟動與生命週期等待改為立即查詢及 5～50 ms 退避；同一命令內依完整檔案身分快取雜湊，保留安裝後重新驗證、fsync 與復原判定。doctor 健康查詢逾時調為 2 秒，Python 退役時沿用既有免檢查路徑。
