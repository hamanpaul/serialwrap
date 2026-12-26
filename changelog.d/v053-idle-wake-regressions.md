---
type: fix
scope: tests
---

補強閒置等待的兩項回歸：直接呼叫 `Clock::wait_until_or_cancel` 預設實作，在讀到舊時間與開始等待之間推進假時鐘；reaper 分開觀測 `request_stop` 與 `allow_exit` 的喚醒及關機階段。分別移除三個通知時，新案例均在 30 秒保護期限轉紅；還原既有產品實作後通過。保留原有案例與斷言，產品行為沒有變更。

I3 保底誤報、deliverer 通知介面與 flash 純 open 的缺口仍待擁有者裁決，未將它們列為已修正。
