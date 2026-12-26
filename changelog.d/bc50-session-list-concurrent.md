---
type: fix
scope: session-list
---

修正 test-fakes 清單等待持有掛鉤表鎖而使並行查詢逾時的問題；未安裝掛鉤時與正式版共用等待路徑，CLI 與 minicom router 可在預設期限內取得未回應列與健康列。
