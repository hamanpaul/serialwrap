---
type: fix
scope: alias
---

修正 YAML target 上的 `alias.set` 將使用者名稱標成 `automatic`，造成切換 dynamic 設定、pin 到另一個 template 並重啟後自訂名稱遺失。現在這條路徑寫入與 Python 基線相同、只含 `session_id` 和 `updated_at` 的列；自動名稱仍保留 `source: automatic` 標記。
