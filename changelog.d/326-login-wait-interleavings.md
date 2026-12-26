---
type: change
scope: tests
---

issue 326 登入等待調查：以逐實例交握固定 RX 副本、判定、清空喚醒與進入時鐘等待之間的順序，檢查登入、regex、shutdown 等待及 FakeClock 的通知保留；另以原始 Recover 情境固定 raw RX 與文字發布分開喚醒兩次的順序。鉤子僅存在於 `test-fakes`，未變更登入判定或產品等待行為；原始偶發卡住尚未重現，不能視為已修復。
