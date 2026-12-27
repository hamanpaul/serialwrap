---
type: fix
scope: capture
---
批次 capture 封口先同步全域終態，再於 reader 閘門外收縮索引，避免其他 session 淘汰較新的結果；封口待重試時立即返回，不等待全域索引鎖。補齊正式 RX 路徑與取樣器等待成品、逾時回收的回歸。
