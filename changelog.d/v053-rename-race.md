---
type: fix
scope: session
---
修正換 profile 的瞬間送出的請求偶爾回 `SESSION_NOT_FOUND`：session 其實還在，只是內部編號剛好改變。現在會送到同一個 session，且只送一次。以 `COM`、別名或編號查詢的規則不變。
