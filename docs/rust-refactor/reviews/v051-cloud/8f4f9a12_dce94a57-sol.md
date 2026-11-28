> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

核對 HEAD：`dce94a57dd02606fb561db31d1cad78d9fb7e7e2`。原多筆 matcher 與超限 fallback 已移除；新窗口的問題另列 B 段。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-e066458-1 | High | 依裁決不處理 | 0 | 登入結束時停用遮罩。 |
| V051-e066458-2 | High | 依裁決不處理 | 0 | 不回顯的重疊情境允許 fail-safe 逾時。 |
| V051-e066458-3 | High | 已修 a59eeb9c | 0 | reader 結束的 evidence gap 處理保留。 |
| V051-e066458-4 | High | 已修 06264e25 | 0 | 原斷言保留。 |
| V051-e066458-5 | High | 已修 06264e25 | 0 | 自動登入逐 byte reader 測試保留。 |
| V051-a59eeb9-1 | High | 已修 b319c0e6 | 0 | 有回顯的前綴分段測試保留。 |
| V051-a59eeb9-2 | High | 依裁決不處理 | 0 | 不回顯的重疊情境依裁決逾時。 |
| V051-b319c0e-1 | High | 已修 48b8308d | 0 | 自動登入依內容遮罩。 |
| V051-b319c0e-2 | Medium | 依裁決不處理 | 3 | 證據型 finding 已結案。 |
| V051-114b4e4-1 | High | 已修 48b8308d | 0 | 原持 fence 等 reader 的設計已移除。 |
| V051-114b4e4-2 | High | 依裁決不處理 | 3 | 證據型 finding 已結案。 |
| V051-48b8308-1 | High | 已修 271cb965 | 0 | 部分／未知 TX reader 案例保留。 |
| V051-48b8308-2 | High | 依裁決不處理 | 1 | 證據型 finding 已結案。 |
| V051-7034d52-1 | High | 已修 271cb965 | 0 | 自動登入部分／未知 TX reader 案例保留。 |
| V051-7034d52-2 | High | 依裁決不處理 | 1 | 證據型 finding 已結案。 |
| V051-8972413-1 | High | 已修 271cb965 | 0 | 自動登入未知 TX 案例保留。 |
| V051-0047421-1 | High | 依裁決不處理 | 4 | 編排者接受替代證據。 |
| V051-0047421-2 | High | 已修 7c243056 | 0 | 依裁決改為 actor 接收時判定。 |
| V051-0047421-3 | High | 已修 dd4b6f01 | 0 | actor 不再重放 RX 至 tracker。 |
| V051-0047421-4 | High | 已修 dd4b6f01 | 0 | 獨立 CR 定向測試保留。 |
| V051-0047421-5 | High | 已修 7f47a5b4 | 0 | 原前綴處理已由窗口遮罩取代。 |
| V051-0047421-6 | High | 已修 46cf8ac4 | 0 | 完成的 TX 不依賴 console record 結算。 |
| V051-0047421-7 | High | 已修 dfe159bd | 0 | profile 更新 matcher 與等待新 profile 的測試保留。 |
| V051-0047421-8 | High | 已修 46cf8ac4 | 0 | 完成的 secret TX 由 writer 記含原 source 的 META。 |
| V051-dfe159b-1 | High | 依裁決不處理 | 3 | 部分寫入缺口移至既有碼待辦。 |
| V051-dfe159b-2 | High | 已修 dd4b6f01 | 0 | tracker 維持 reader 單一 RX 寫入者。 |
| V051-dfe159b-3 | High | 已修 dd4b6f01 | 0 | 依裁決不再按 console lifetime 結算。 |
| V051-dfe159b-4 | High | 已修 dd4b6f01 | 0 | 無效 UTF-8 後的有效提示測試保留。 |
| V051-dfe159b-5 | Medium | 已修 2ac7dc6d | 0 | profile 測試等待新 profile 與 `ATTACHED`。 |
| V051-37fe9ae-1 | High | 依裁決不處理 | 2 | 部分寫入缺口移至既有碼待辦。 |
| V051-37fe9ae-2 | High | 已修 7f47a5b4 | 0 | 原前綴處理已由窗口遮罩取代。 |
| V051-37fe9ae-3 | Medium | 已修 7f47a5b4 | 0 | line-buffer 依行分段的測試保留。 |
| V051-37fe9ae-4 | High | 已修 7f47a5b4 | 0 | sink 解碼與洩漏偵測保留。 |
| V051-7f47a5b-1 | High | 已修 46cf8ac4 | 0 | 提示後逐鍵回顯案例保留。 |
| V051-7f47a5b-2 | High | 已修 46cf8ac4 | 0 | 完成的 job 可寫 META。 |
| V051-7f47a5b-3 | High | 依裁決不處理 | 1 | 部分寫入缺口移至既有碼待辦。 |
| V051-7f47a5b-4 | High | 已修 6a4cdaaa | 0 | 已移除手動 `interactive_close`。 |
| V051-7f47a5b-5 | High | 已修 46cf8ac4 | 0 | 原無界 console 緩衝已移除；證據依後續裁決結案。 |
| V051-46cf8ac-1 | High | 已修 7c243056 | 0 | actor 判定沿 lease 與 writer 傳遞。 |
| V051-46cf8ac-2 | High | 已修 cce325b7 | 0 | tracker 鎖未跨阻塞寫入；受控 shutdown 測試保留。 |
| V051-46cf8ac-3 | High | 依裁決不處理 | 0 | 部分寫入缺口移至既有碼待辦。 |
| V051-46cf8ac-4 | High | 依裁決不處理 | 2 | 編排者接受當時的替代證據；本輪測試改動另見 B-3。 |
| V051-6a4cdaa-1 | High | 已修 7c243056 | 0 | writer 不再依提交時窗口重判。 |
| V051-6a4cdaa-2 | High | 已修 cce325b7 | 0 | 原指定交錯測試保留。 |
| V051-6a4cdaa-3 | High | 依裁決不處理 | 1 | 舊 console 緩衝的修前紅燈依裁決結案。 |
| V051-6a4cdaa-4 | High | 已修 cce325b7 | 0 | shutdown 結果先於手動放行。 |
| V051-cce325b-1 | High | 已修 7c243056 | 0 | 判定點依裁決改為 actor 接收時。 |
| V051-cce325b-2 | High | 已修 7c243056 | 0 | 原前綴比對機制已由窗口遮罩取代。 |
| V051-cce325b-3 | High | 依裁決不處理 | 0 | 舊 console 緩衝的修前紅燈依裁決結案。 |
| V051-7c24305-1 | High | 已修 ff2ae20d | 0 | deferred 輸入及撤銷後 restore 保留分類邊界。 |
| V051-ff2ae20-1 | High | 已修 8f4f9a12 | 0 | 原超限及後續 secret 案例已處理。 |
| V051-ff2ae20-2 | High | 已修 dce94a57 | 0 | 多筆 matcher 已依裁決移除；窗口新問題見 B。 |
| V051-8a65323-1 | High | 已修 8f4f9a12 | 0 | 原超限重繪反例已有測試；本輪測試改動另見 B-3。 |
| V051-8a65323-2 | High | 已修 dce94a57 | 0 | 多筆 matcher 已依裁決移除；窗口新問題見 B。 |
| V051-8a65323-3 | High | 已修 8f4f9a12 | 0 | 原超限保護已由窗口設計取代。 |
| V051-8f4f9a1-1 | High | 已修 dce94a57 | 0 | 造成前綴提早消耗的多筆 matcher 已移除。 |
| V051-8f4f9a1-2 | High | 已修 dce94a57 | 0 | 原持續啟用的超限 fallback 已移除；窗口結算問題見 B-2。 |
| V051-8f4f9a1-3 | High | 依裁決不處理 | 0 | 證據型 finding 已依 11/26 裁決結案。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1. 逐項處理、提供紅綠證據 | 部分完成 | `dce94a57` 移除原 matcher，並新增窗口測試。紅燈 log 記有命令、HEAD、產品與測試 SHA；產品 SHA 對得上 `8a653235`，測試 SHA 對得上 `dce94a57`。但窗口仍有 B-1、B-2，實作者回報 `SPEC-GAPS：無`。 |
| 2. 不放寬既有斷言、不刪除或改名測試、不擴大範圍 | 部分完成 | L1 鎖為 add-only；既有測試的逐 byte 與 event 完成斷言被弱化，見 B-3。 |
| 3. finding 對照、驗收與 commit 可追溯 | 完成 dce94a57 | 實作者回報逐項對照與 SHA；本次核對了指定紅綠 log 的檔案 SHA。 |
| 4. 落實手動窗口、自動登入保留、四出口測試與 BC-16 | 部分完成 | BC-16 已記錄非同步輸出會被遮罩；兩個相關測試檔共 68 項通過，但窗口起點與結算仍有 B-1、B-2。 |
| 5. 不全域格式化，交編排者後續驗收 | 完成 dce94a57 | diff 未見全域格式化。實作者回報已執行還原腳本；本次因明確唯讀限制未重新執行該會寫檔的腳本。 |

本次定向執行 `cargo test --locked -p sw-daemon --features test-fakes --test issue311_window_regression --test issue311_secret_echo`：分別 **26 passed**、**42 passed**。未跑完整 pytest、Docker／bundle、Windows 原生或實機測試；審查後工作樹乾淨。

## B 新發現

1. **V051-dce94a5-1 [High]** [uart_bridge.rs:453](crates/sw-core/src/uart_bridge.rs:453) — **第一個 secret byte 尚未寫出，窗口就已開始遮罩 RX。**`begin_human_secret_window_write` 在呼叫 `write_gated` 前設 `human_input_open = true`。若 UART 寫入一直 would-block、實際已送出 0 bytes，期間 DUT 輸出 `unblocked-input-123`，程式仍將它換成等長 `*`；裁決要求從第一個 secret byte **寫出開始**遮罩。既有的 `issue312_would_block_human_tx_keeps_rx_and_shutdown_moving` 也被改成期待這種遮罩。

   **確切修法：**讓窗口起點與第一個實際提交的 secret byte 同步，避免在零 bytes 寫出的等待期間遮罩一般 RX，同時保留 reader 與 shutdown 可前進的性質；以受控 would-block 測試驗證零 TX 時一般 RX 原文，以及首 byte 寫出後的回顯遮罩。

2. **V051-dce94a5-2 [High]** [uart_bridge.rs:463](crates/sw-core/src/uart_bridge.rs:463) — **RX 行尾在 `write_gated` 返回前被 reader 處理時，窗口錯過結束邊界，損毀後續一般輸出。**例如 UART 已接受 `secret\r`，DUT 立即回 `secret\r\n`，reader 在 writer 回報完成前處理該 RX；此時 `human_rx_newlines_pending` 尚為 0，行尾不會結算窗口。writer 返回後才把 pending 加一，接著 `Access granted\r\n` 被錯誤遮成 `**************\r\n`。從目前產品檔擷取窗口結算與遮罩函式的隔離實跑得到此輸出；這不是四出口整合實跑。reader 在發布前套用遮罩，因此受影響的資料會送往各 RX 出口。

   **確切修法：**保存並協調實際 TX 換行與 reader RX 行尾的先後證據，使已在途寫入完成時能正確結算期間已收到的行尾；補受控交錯測試，讓 UART 已接受換行但 writer 尚未返回，驗證四出口的 echo 遮罩、後續一般輸出與 prompt 原文。

3. **V051-dce94a5-3 [High]** [issue311_window_regression.rs:1901](crates/sw-daemon/tests/issue311_window_regression.rs:1901) — **既有測試的逐 byte 與 event 完成斷言被弱化，未完成「不得放寬既有斷言」的範圍。**`issue312_echo_registration_over_1024_masks_the_entire_rx_line` 原本逐 byte 注入 1061-byte echo，逐步檢查 console、WAL、agent log，並在每一步檢查 event 不含明文；本輪改成一次注入整段、只檢查最終結果。另兩處原本等待 `match_recorded` **及** `fire_completed`，本輪只等待 `match_recorded`。因此若只在跨 RX chunk 邊界短暫洩漏，或 event 已記錄但未完成 fire，改後測試可能通過。

   **確切修法：**保留既有節點與可適用的逐 byte 四出口斷言，恢復 event 完成條件；新增窗口行為測試可另行保留。若特定舊斷言與裁決確實衝突，逐項交編排者裁決，不自行降低覆蓋。

## 既有碼待辦（不計入結論）

- OS 已接受部分 TX、`write_gated` 尚未返回時若異常終止，既有 TX WAL 可能缺少已送出的前綴；依裁決由其他工作包處理。
- `ATTACHED` 下 line-buffer 命令仍受既有 READY 出列條件限制。

## 對裁決的異議（不計入結論）

11/26 的窗口裁決以輸入換行後的第一個 RX 換行結束遮罩。若 DUT 在實際密碼回顯前先送一行非同步 log，該行會被遮罩並結束窗口，之後延遲到達的密碼回顯可能以明文發布。這是裁決所選邊界的具體安全取捨，建議由編排者確認是否接受並補入已知限制。

結論：需修正