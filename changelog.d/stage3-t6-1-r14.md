---
type: fix
scope: stage3
---

### Fixed
- T6-1 A/B runner 僅在列冊、結束時間來源與 cleanup 的外部呼叫尚未觀察到返回時，於 K／S 中斷後補做一次；cleanup 的重入行為與逐次依賴事件均納入驗證。
