---
type: fix
scope: alias
---

修正 YAML target 上的 `alias.set` 在名稱符合 `<template>+<數字>` 時被誤判為自動 alias，導致切換 dynamic 設定、pin 到另一個 template 並重啟後自訂名稱遺失。現在使用者自訂列包含 Python 基線的 `session_id`、`updated_at`，並加上 `source: session`；Python 0.4.x 讀取後會保留這個未知欄位，自動名稱仍保留 `source: automatic` 標記。

再次設定 alias 時，舊的同 session 自訂列會保留供診斷並標記為停用，退出 alias 解析但仍保留 owner 衝突保護，直到 `alias.unassign` 釋放；系統時間回撥也不會重新選用較舊名稱。
