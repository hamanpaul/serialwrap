---
type: fix
scope: tests
---

密碼遮罩回歸測試（`issue311_window_regression`）的失敗保護由 3～10 秒改為 30 秒：主機忙碌時外部事件程式還沒跑完就被判失敗，main 上同樣會發生。關機期限與「不得超過」類的判準不變。`issue312_drain_timeout_recovers_and_masks_at_most_one_extra_line` 原本要等到測試自己的保護到期才往下走，改為直接注入板端回覆，真正驗到兩秒上限之後的恢復。
