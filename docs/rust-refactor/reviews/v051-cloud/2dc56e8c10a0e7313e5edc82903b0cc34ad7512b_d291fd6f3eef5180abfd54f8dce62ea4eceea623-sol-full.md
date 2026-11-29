> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

無。

## B 新發現

**V051-d291fd6-1 [High]** [session_core.rs:3015](crates/sw-core/src/session_core.rs:3015) — 人工 attach 在自動重試開埠在途時，重置預算會同時刪掉仍需用來收斂該次開埠的標記。

具體情境：自動重試已發出 `OpenBridge`、尚未收到結果；此時 `device.attach` 成功接管並呼叫 `reset_reprobe_progress()`，清除 `pending_not_found_retry`。接著：

- 若操作者執行 `session.bind`，就無法進入 [專為在途重試設計的取消及等待路徑](crates/sw-core/src/session_core.rs:4205)，而是直接回 `SESSION_RECOVERING`；原開埠仍可完成並接上舊裝置。
- 若在途開埠被遲到的關閉屏障以 `CloseBlocked` 擋下，因標記已消失，無法走 [還原 `DETACHED` 與重試狀態的分支](crates/sw-core/src/session_core.rs:4672)。一般分支又因沒有 `pending_attach` 直接返回，session 留在 `ATTACHING`，後續 tick 不會重試。

**修法：**將「重置共用重試預算」與「清除在途開埠身分」分開。人工介入可重置預算，但要保留在途作業的世代與取消／屏障收斂資訊直到開埠終態，並確保屏障拒絕後使用重置後的預算恢復可重試狀態。補受控測試涵蓋「在途重試 → 人工 attach → bind」及「在途重試 → 人工 attach → `CloseBlocked`」。

以上情境依程式路徑判讀，**尚未以新增受控測試實跑重現**。

本次定向驗證：`sw-core` 重試測試 14 通過、`sw-daemon` RPC 測試 4 通過、F4 純邏輯測試 3 通過。F4 測試使用 `--noconftest` 避免觸碰 production live guard，因此有兩個未註冊 marker 警告。紅綠燈紀錄中的產品與測試檔 SHA-256 已核對相符。未執行完整測試、Windows 原生測試或 F4 實機測試。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正