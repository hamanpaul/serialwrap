---
type: fix
scope: i294-fakeclock
---

### Fixed

- 為 issue 294 的測試新增 accepted-snapshot 屏障，確認 evaluator 已辨識本次命令的輸出／prompt，或已接受本次負例 snapshot，再推進 FakeClock；成功案例等命令結算後才跨過期限，避免 RX 到達與 evaluator 完成之間的排程競態。
- 修正測試用 snapshot hook 的鎖釋放與重新掛載順序，並記錄 regex waiter 已檢查的 RX 終點，讓 recovery 與 timeout 測試能等待本回合指定輸出。
