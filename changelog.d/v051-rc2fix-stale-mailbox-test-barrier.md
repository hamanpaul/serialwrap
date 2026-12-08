---
type: fix
scope: tests
---
`crates/sw-core/tests/timeout_recovery_keys.rs` 的 `stale_mailbox_input_after_recovery_is_not_replayed` 測試台順序競態修正（純測試，不改產品碼）：裝上 `RecoveryStart` 屏障後原本呼叫 `h.advance(2s)`，其結尾的同步 `get_state` 與 op runner 自行送出的 `RecoveryStart` 同走 control lane；`RecoveryStart` 先入列時 actor 停在測試屏障上，`get_state` 等滿 5 s 後 internal timeout（`--exact` 單跑約 1/100）。

修法：屏障 entered 之前只推進 FakeClock（兩次 1 s）並投遞 `ControlEvent::Tick`，不做任何同步 RPC；斷言與語意不變（recovery 之後 stale mailbox 輸入不得重播）。以暫時移除 `RecoveryStart` 的 `invalidate_input` 驗證測試仍會紅在「舊 epoch input 不得回放」斷言（`--exact` 19/20 與修正前相同；整支 binary 平行跑修正後 83/100、修正前 94/100，差異可能來自時序雜訊，也可能是推進方式改變所致，未能分辨）；該負向斷言本身在 `is_done` 後立刻檢查，回放尚未寫出時會漏紅，修正前就存在，不在本修正範圍。同檔其餘 `h.advance`／`advance_until` 呼叫都在屏障之外，不受影響；另一個 `RecoveryStart` 屏障測試（`stale_recovery_start_does_not_invalidate_new_connection_input`）在 entered 前不做同步 RPC。不新增、改名或移除任何 nodeid。
