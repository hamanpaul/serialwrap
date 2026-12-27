---
type: perf
scope: doctor
---

將 Python 與 PyYAML 診斷合併為同一次隔離直譯器執行，與其他獨立檢查同時進行；維持既有輸出順序、逐項錯誤說明與五秒逾時，單項失敗或恐慌仍保留其他結果。
安裝包僅為 yaml 附上可重現的 unchecked-hash 編譯檔，納入既有 SHA256SUMS 驗證；維持 runtime 的 `-I -B`。
