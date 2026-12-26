---
type: perf
scope: cli
---

`daemon start`、`doctor`、`setup` 更快：

- 啟動後立刻詢問 daemon 是否就緒，間隔由 5 ms 逐步拉長到 50 ms；之前固定每 200 ms 問一次。
- 同一次命令內，同一個檔案只讀取計算一次雜湊；安裝後的重新驗證照樣保留。
- daemon 剛回應就結束時，會正確回報啟動失敗，不再誤報成功。
- `doctor` 查詢 daemon 的期限由 0.5 秒改為 2 秒，session 多時不再誤報連不上。
