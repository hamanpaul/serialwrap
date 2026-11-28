> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

無。

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1. 查清原有收尾點並寫進回報 | 部分完成 | 程式已改為共用收尾函式，但實作者回報未逐項列出修前所有狀態轉換及觸發條件；見 B-3。 |
| 2. 純讀、終態後收尾及無輪詢收斂 | 部分完成 | `0dc8ac1d` 移除了讀取時的狀態變更並加入 Tick 收尾；已收到但尚未由 actor 處理的 RX 可能被漏掉，見 B-1。 |
| 3. 四項驗收測試與 RPC 入口 | 完成 `0dc8ac1d` | 四支 [i309 RPC 測試](crates/sw-daemon/tests/i309_capture.rs:127)實跑 **4 passed**。紅燈記錄的產品碼追溯證據不足，見 B-4。 |
| 4. BC-15、A/B 與 L1 鎖 | 完成 `0dc8ac1d` | BC-15 已登錄並加入 coverage map；四個新節點已加入三個 Linux L1 集合。Windows 原生集合尚待收集，不能視為已驗證。 |
| 5. 中英 README 與 changelog | 完成 `0dc8ac1d` | [README](README.md:428) 中英段及指定 changelog fragment 均已更新。 |

## B 新發現

**V051-0dc8ac1-1 [High]** [session_core.rs:8079](crates/sw-core/src/session_core.rs:8079) — Tick 會在結算已收到的 RX 之前封口。命令終態後，假設 quiet window 為 1 秒，DUT 在第 0.9 秒送出尾端資料，reader 已寫入 WAL 並將 RX 排入 data lane，但 actor 忙到第 1 秒；[actor.rs:599](crates/sw-core/src/actor.rs:599) 會先派發 Tick。此時 `last_activity` 尚未更新，capture 被標成 `done`；隨後處理 RX 時，[capture_rx](crates/sw-core/src/session_core.rs:8118) 因非 `active` 略過資料，`result_tail` 因而漏收且不會標示 `lost`。

確切修法：收尾前以 reader RX watermark／屏障與收尾決策同步，先結算截止點前已收到的 RX，再判斷 quiet window；補受控交錯測試，讓 RX 先入列、Tick 先到期，驗證內容與 `last_seq` 均保留，且該 RX 延長窗口。

**V051-0dc8ac1-2 [High]** [session_core.rs:8111](crates/sw-core/src/session_core.rs:8111) — 共用的終態 capture 路徑也用於前景 `line` 命令，卻一律改成延遲收尾。具體而言，前景 `ls` 遇 `PROMPT_TIMEOUT` 後立即查 `result_tail`，修前與 [Python 基線](sw_core/session_manager.py:6379)回 `status: error`；本提交回 `status: active` 並帶 `PROMPT_TIMEOUT`，直到 quiet window 後才變 `error`。既有測試也被改成先接受 `active`、推進兩秒後才檢查 `error`，見 [command_exec.rs:3182](crates/sw-core/tests/command_exec.rs:3182)。這超出 BC-15 的 background 範圍，亦改弱了原即時終態斷言。

確切修法：依執行模式區分，保留前景 terminal capture 的即時 `error`／`done`，僅對 background 套用新尾端窗口；還原原節點的即時斷言，另測 background timeout 的收尾。

**V051-0dc8ac1-3 [High]** [session_core.rs:8089](crates/sw-core/src/session_core.rs:8089) — 本項要求在回報中列出**修前所有收尾點及觸發條件**，實作者回報只描述了修後的共同轉換、Tick 和強制收尾，未逐項交代修前路徑，且未列為 SPEC-GAPS。這項交付要求因此尚未完成。

確切修法：補交以 `2dc56e8c` 為基準的清單：讀取結果時 quiet window 到期、非 background 命令開始、`set_terminal_capture` 處理終態、session detach；各自寫明觸發條件及 `done`／`error` 的結果，並附程式位置。

**V051-0dc8ac1-4 [Medium]** [red-rpc.txt](~/.cache/serialwrap-cargo/v051-i309/i309-evidence/red-rpc.txt:1) — 紅燈 log 有命令、HEAD 和測試檔 SHA，但缺少產品檔 SHA 或可證明產品碼無未提交差異的資料。若執行時產品碼相對 HEAD 有未提交修改，現有 log 無法確認紅燈實際來自 `2dc56e8c` 的產品碼；測試檔 SHA 與目前提交一致，但不足以證明產品碼身分。

確切修法：在修前產品碼上重跑定向紅燈，於同一份 log 記錄命令、HEAD、產品檔與測試檔 SHA；若無法取得可信的修前證據，列為 SPEC-GAP 並交編排者裁決。

本次驗證：i309 RPC 測試 **4 passed**；受影響的前景逾時測試 **1 passed**；契約與凍結集合定向 pytest **347 passed、2 warnings**；`tools.contracts check` 通過。工作樹維持乾淨；未跑完整 pytest、Docker、bundle 或 Windows 原生測試。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正