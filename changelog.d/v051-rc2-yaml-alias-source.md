---
type: fix
scope: alias
---

修正 YAML target 上的 `alias.set` 在名稱符合 `<template>+<數字>` 時被誤判為自動 alias，導致切換 dynamic 設定、pin 到另一個 template 並重啟後自訂名稱遺失。現在使用者自訂列包含 Python 基線的 `session_id`、`updated_at`，並加上 `source: session`；Python 0.4.x 讀取後會保留這個未知欄位，自動名稱仍保留 `source: automatic` 標記。
