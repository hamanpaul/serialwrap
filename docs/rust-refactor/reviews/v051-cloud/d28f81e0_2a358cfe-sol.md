> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-0dc8ac1-1 | High | 已修 `d215c4d7`、`82d97db7` | 0 | reader 在途屏障保留。 |
| V051-0dc8ac1-2 | High | 已修 `575e7c07` | 0 | 本輪未改前景 terminal capture 收尾路徑。 |
| V051-0dc8ac1-3 | High | 已修 `575e7c07` | 0 | 本輪未改該修復路徑。 |
| V051-0dc8ac1-4 | Medium | 已修 `d215c4d7` | 0 | 沿用前輪核對；本輪未改相關路徑。 |
| V051-575e7c0-1 | High | 已修 `d215c4d7`、`82d97db7` | 0 | 既有 RX 屏障保留，相關定向測試通過。 |
| V051-575e7c0-2 | High | 已修 `d215c4d7` | 0 | 本輪未改 RPC 測試同步條件。 |
| V051-d215c4d-1 | High | 已修 `82d97db7` | 0 | 非阻塞收尾與 reader 在途屏障保留。 |
| V051-d215c4d-2 | High | 已修 `82d97db7` | 0 | 沿用前輪核對；本輪未改相關路徑。 |
| V051-82d97db-1 | High | 已修 `ce239b5c`、`53a1799d` | 0 | RX 接收時間仍傳至 actor。 |
| V051-82d97db-2 | Medium | 已修 `ce239b5c` | 0 | 本輪未改 RPC 測試同步條件。 |
| V051-3fcf597-1 | High | 已修 `53a1799d` | 0 | 較早 RX 不倒退活動時間的定向測試通過。 |
| V051-3fcf597-2 | High | 已修 `53a1799d` | 0 | 沿用前輪核對；本輪未改相關路徑。 |
| V051-53a1799-1 | High | 已修 `2a358cfe` | 0 | RX 在 WAL 前取得序號；原交錯的受控測試通過。另一本輪交錯見 B。 |
| V051-3830fbb-1 | High | 已修 `2a358cfe` | 0 | 終態快照可涵蓋尚未寫入 WAL 的 RX；另一本輪交錯見 B。 |
| V051-3830fbb-2 | High | 已修 `2a358cfe` | 0 | 已重建早到 RX 紅燈；記錄的三個產品檔雜湊與 `53a1799d` Git 內容一致。 |
| V051-d28f81e-1 | High | 已修 `2a358cfe` | 0 | 以接收序號取代 WAL 序號，覆蓋原本 WAL 前暫停的交錯。 |
| V051-d28f81e-2 | High | 已修 `2a358cfe` | 0 | [紅綠紀錄](<~/.cache/serialwrap-cargo/v051-i309/evidence/i309-f4/red-earlier-rx-53a1799d.log>)包含命令、HEAD、產品及測試檔雜湊與結果；最終版同名測試通過。 |
| V051-d28f81e-3 | High | 依裁決不處理 | 0 | 裁決改以接收序號快照判定終態前後，不採原 finding 要求的時間優先判準。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1. 逐項處理 finding，提供修前紅燈或反例 | 完成 `2a358cfe` | 回報有逐項對照；早到 RX 與受控交錯有修前紅燈紀錄。 |
| 2. 保留既有斷言與測試、不擴大範圍 | 完成 `2a358cfe` | 測試 diff 只有新增；L1 鎖檔新增三個節點至三個集合。 |
| 3. finding 對照與可追溯驗收回報 | 完成 `2a358cfe` | 回報列出對照、提交 SHA 與驗收紀錄；產品檔雜湊已與 Git 核對。 |
| 4. 接收序號裁決、三個受控案例及早到 RX 證據 | 部分完成 | 三個指定交錯測試已加入並通過，但 timeout／recovered 路徑會覆寫第一次終態快照，見 B。實作者回報 SPEC-GAPS 為無。 |
| 5. 保留 reader 在途同步、接收時間與 RPC 同步 | 完成 `2a358cfe` | 本輪保留上述機制；相關定向測試通過。 |

本次在 `2a358cfe` 執行 `cargo test -p sw-core --features test-fakes --test command_exec i309_ -- --test-threads=1`，結果 **9 passed**。未執行完整 pytest、Docker、bundle、Windows 原生或實體 UART。工作樹維持乾淨；執行模型是否為指定的 `gpt-6.1-terra xhigh` 無法由本環境核實。

## B 新發現

**V051-2a358cf-1 [High]** [session_core.rs:8182](crates/sw-core/src/session_core.rs:8182)、[session_core.rs:8841](crates/sw-core/src/session_core.rs:8841)、[capture.rs:194](crates/sw-core/src/capture.rs:194) — **同一次終態處理會拍兩次快照，後一次覆寫第一次。** Background 命令走 `PromptTimeout` 或 `Recovered` 時，`set_terminal_capture` 先拍快照並呼叫 `mark_terminal`；返回後，`finish_command` 又拍一次並呼叫 `mark_terminal`，後者仍會覆寫 `terminal_receive_seq`。

具體交錯：`quiet_window_s=0`，第一次快照為 N、capture 已標記 terminal；接著 reader 收到 RX 並取得 N+1，但尚未 append WAL；actor 再拍第二次快照 N+1，覆寫原快照。該 RX dispatch 時會被視為快照前資料而收入 capture；依第一次終態快照，它應由到期的 quiet window 排除。現有「快照後 RX」測試等整個命令處理完成才注入 RX，因此沒有覆蓋兩次快照之間的交錯。此情境為程式路徑推導，本次未實跑重現。

確切修法：每個 capture 的終態只決定一次接收序號快照，後續終態處理不得覆寫；新增受控測試，在第一次標記終態後、第二處原快照前注入 RX，驗證內容、`last_seq`、終態及無輪詢收尾。

## 既有碼待辦（不計入結論）

實作者的 workspace 測試紀錄顯示 `sw-pal::fs_lock::file_lock_nonblocking_contention_wouldblock` 在 `d28f81e0` 基線及候選版均失敗；本次未重跑該測試，也未診斷原因。

## 對裁決的異議（不計入結論）

無。

結論：需修正