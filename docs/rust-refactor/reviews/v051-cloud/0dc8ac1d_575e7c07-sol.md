> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-0dc8ac1-1 | High | 未修 | 2 | `575e7c07` 修正了 RX **已入列**時的交錯，定向測試通過；但 reader 已收到並寫入 WAL、尚未發布 watermark 時，Tick 仍可能先封口。見 B-1。 |
| V051-0dc8ac1-2 | High | 已修 `575e7c07` | 0 | 前景 terminal capture 恢復立即收尾，原即時 `error` 斷言已還原；定向測試通過。 |
| V051-0dc8ac1-3 | High | 已修 `575e7c07`＋實作者回報 | 0 | 回報已列出以 `2dc56e8c` 為準的四條舊收尾路徑；已對照修前程式。 |
| V051-0dc8ac1-4 | Medium | 未修 | 2 | 新增的兩份紅燈紀錄釘定的是 **`0dc8ac1d` 上第二輪的測試**；原四支 RPC 測試在 `2dc56e8c` 的 [red-rpc.txt](~/.cache/serialwrap-cargo/v051-i309/i309-evidence/red-rpc.txt:1) 仍沒有產品檔 SHA 或乾淨差異證明，也未列 SPEC-GAP。見 B-2。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1. 查清修前收尾點並回報 | 完成 `575e7c07` | 實作者回報列出讀取時、非 background 命令開始、terminal capture 與 detach 四條路徑；已對照 `2dc56e8c`。 |
| 2. 純讀、終態後收尾、結算已收到的 RX、無輪詢收斂 | 部分完成 | [result-tail](crates/sw-core/src/session_core.rs:8154) 為純讀，Tick 可自主收尾；但 watermark 發布前仍有漏收窗口，見 B-1。 |
| 3. 四項驗收測試、RPC 入口與修前紅燈 | 部分完成 | 四支 [RPC 測試](crates/sw-daemon/tests/i309_capture.rs:127) 本輪實跑 **4 passed**；修前產品碼身分仍不可追溯，見 B-2。快速完成案例在原紅燈紀錄中已通過，屬守護測試。 |
| 4. BC-15、A/B 與 L1 鎖 | 完成 `0dc8ac1d`、`575e7c07` | BC-15 已登錄，coverage 與 Linux L1 節點已追加；Windows 原生 L1 尚未收集，不能視為已驗證。 |
| 5. 中英 README 與 changelog | 完成 `0dc8ac1d` | [README](README.md:431) 中英段及指定 changelog fragment 已更新。 |

本輪另實跑 queued RX 與前景逾時定向測試，各 **1 passed**。未跑完整 pytest、Docker、bundle、Windows 原生測試或實體 UART；工作樹維持乾淨。

## B 新發現

**V051-575e7c0-1 [High]** [session_core.rs:6537](crates/sw-core/src/session_core.rs:6537) — 收尾屏障只看已發布的 watermark，無法涵蓋 reader 已收到、但尚未更新 watermark 的 RX。具體情境：quiet window 為 1 秒，reader 在第 0.9 秒讀到 `LATE`，並在 [uart_bridge.rs:547](crates/sw-core/src/uart_bridge.rs:547) 寫入 WAL 後、[發布 watermark](crates/sw-core/src/uart_bridge.rs:579) 前被排程暫停。第 1 秒 Tick 看到舊 watermark 已結算而封口；reader 恢復後該 RX 才入列，[capture_rx](crates/sw-core/src/session_core.rs:8143) 會跳過已結束的 capture，結果漏掉 `LATE`，也不會因此標示 `lost`。目前測試明確等待 watermark 更新及資料入列，只涵蓋較晚的交錯。

確切修法：讓收尾決策與 reader 的**接收／在途階段**同步，確保截止前已收到的 RX 都已結算，再判斷 quiet window；補一支在 WAL 寫入後、watermark 發布前暫停 reader 的受控測試，驗證內容、`last_seq` 與窗口延長。這也是 A 中 V051-0dc8ac1-1 尚未完成的部分。

**V051-575e7c0-2 [High]** [red-rpc.txt](~/.cache/serialwrap-cargo/v051-i309/i309-evidence/red-rpc.txt:1) — 本項要求修前紅燈可追溯，但原 RPC 紅燈只記錄 `2dc56e8c` HEAD 與測試檔 SHA；新提交的兩份紅燈是在 `0dc8ac1d` 測另一組修正，不能證明原測試當時載入的產品碼。實作者未將此缺口列入 SPEC-GAPS，因此完整性項目 3 尚未完成。

確切修法：在 `2dc56e8c` 產品碼上重跑原定向紅燈，於同一份紀錄中包含命令、HEAD、產品檔與測試檔 SHA；若無法取得可信證據，列入 SPEC-GAPS、說明原因並交編排者裁決。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正