---
type: fix
scope: device
---

device attach 成功後立即清除 last_error 與 last_error_detail，不再停在 RELEASED 直到 READY。
