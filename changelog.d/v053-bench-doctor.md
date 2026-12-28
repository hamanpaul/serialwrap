---
type: fix
scope: bench
---
效能量測台可以量 `doctor` 了：管理類情境跑在隔離的 user namespace，對應不到主機的 `dialout` 群組，先前因此整筆作廢。現在只在這個隔離環境容許 `dialout` 一項不過，其他檢查照舊必須通過。
