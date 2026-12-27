---
type: fix
scope: sw-core
---
事件觸發期限重評時，只有具備資格的重探或已到期的 passthrough 轉態才讀取 TX fence，避免唯讀 session 查詢被無關的背景 OS 提交阻塞。
