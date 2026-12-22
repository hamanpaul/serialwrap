---
type: fix
scope: stage3
---

出口組合不再遺失已核實的產品 FAIL：某一段的執行地點缺漏或不合法、或同一地點重複兩段時，段內已核實的 B 側失敗仍讓出口與該列判 FAIL，該段照舊不解決任何列。處置檔的 `disposition` 欄位型別不合時改以 `DispositionError` 拒收整個檔，不再洩漏 `TypeError`。
