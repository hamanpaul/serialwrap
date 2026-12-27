---
type: fix
scope: sw-core
---
測試觀察器以控制通知要求命令等待者重看快照，假時鐘的靜止探測同時通知事件佇列；sans-IO 測試先代收 reader 結算通知再等待靜止，保留既有 snapshot 與 capture 斷言。
