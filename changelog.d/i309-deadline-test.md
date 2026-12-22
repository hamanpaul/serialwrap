---
type: fix
scope: tests
---

修正 sw-core 測試 `i309_background_capture_waits_for_rx_inflight_before_finalizing` 的偶發失敗：延長後的截止點是 late RX 接收時間後 1 秒，產品以大於等於判定到期，測試原本恰在截止點斷言 capture 仍為 active，改為在截止點前 100 ms 斷言並先結算延後的收尾；僅改測試，產品行為不變。
