---
type: fix
scope: tests
---

修正 `i363_guard_background_ignores_quiet` 的測試時序缺口：斷言前先輪詢 `ResultTail`，等最後一筆雜訊進入 background capture，避免 actor 排程落後時 capture 為空而偶發紅燈；只改測試，產品行為不變。
