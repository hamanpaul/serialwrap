---
type: fix
scope: test
---
修正 `cov_spool` 偶發失敗（issue 518，不影響產品）：寫入執行緒重試刪檔時，測試專用的 `wait_idle()` 會提早回報閒置；現在重試期間也算忙碌。
