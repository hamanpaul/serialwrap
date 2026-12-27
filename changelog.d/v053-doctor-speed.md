---
type: perf
scope: cli
---
加快診斷與狀態查詢：

- `doctor` 約由 85 ms 降到 33 ms（參考值）：Python 與 PyYAML 只啟動一次直譯器檢查，並和其他檢查同時進行；輸出順序、內容與逾時不變，其中一項失敗、中斷或逾時不影響其他結果。
- 安裝包附上 PyYAML 的編譯檔，內容可重現並列入 `SHA256SUMS`。
- `health.status` 與 `daemon status` 每次查詢只掃描一次行程，8 個 session 時約快一倍；每次仍重新掃描，不沿用舊結果。
