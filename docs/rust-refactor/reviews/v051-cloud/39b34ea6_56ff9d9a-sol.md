> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-4adb558-1 | High | 已修 d9dd8225 | 0 | 本輪未改動該修正。 |
| V051-229af1c-1 | High | 依裁決不處理 | 0 | 更正後裁決允許非零 quiet window 內的 RX 更新 `last_seq`。 |
| V051-229af1c-2 | High | 依裁決不處理 | 0 | 更正後裁決明定清理後為空的 RX 不更新 `last_seq`。 |
| V051-229af1c-3 | Medium | 已修 907b72d6 | 0 | 本輪未撤回既有修正。 |
| V051-907b72d-1 | High | 已修 39b34ea6 | 0 | 原 finding 的失配、完整命中與登入結束情境仍有測試；停止結算另見下一項。 |
| V051-39b34ea-1 | High | **未修** | **1** | 原例子的 WAL、event、console、capture 已改善，但 RX 視窗仍少一個已結算位元組，見下方。 |
| V051-39b34ea-2 | Medium | **未修** | **1** | 舊紅燈缺產品檔雜湊；重建紀錄顯示在 `907b72d6` 產品碼上因缺少測試 helper 而編譯失敗，不能證明行為紅燈。已列 SPEC-GAP，提供的裁決中尚無結案決定。 |

**V051-39b34ea-1 的剩餘缺陷：** secret 為 `abcdef`，依序收到 `helloab`、`a`、`a` 後停止，最後一個 `a` 是未決前綴；先前已結算的輸出應為 `hello***`。實際 RX 視窗為 `hello**`：最後一筆 read 雖然帶有前一次前綴失配後釋出的 `*`，其 WAL bytes 因未決後綴被截成空，因而在 [uart_bridge.rs:4729](crates/sw-core/src/uart_bridge.rs:4729) 連同 `rx_window` 一起跳過。[新增測試](crates/sw-core/tests/rx_reader.rs:506) 把 `hello**` 寫成預期值，所以測試通過仍未涵蓋完整修復。

確切修法：分別結算 WAL bytes 與已安全釋出的 RX 視窗內容；即使某筆的 WAL bytes 截斷後為空，也要依序發布其已結算的 `rx_window`，只省略最後未決前綴。將該受控測試的 RX 視窗預期改為 `hello***`，並同時核對其他出口及 gap。

## B 新發現

**V051-56ff9d9-1 [High]** [uart_bridge.rs:4766](crates/sw-core/src/uart_bridge.rs:4766) — 新增的 event 缺口與未決 secret 前綴缺口共用 256 筆上限，可能使未落 WAL 的前綴沒有任何對應紀錄。

具體情境：secret 為 `abcdef`，先收到 `helloab`，再分 256 筆各收到 `a`；停止時 event 佇列持續滿載。結算產生 256 筆可發布資料，但每筆 event 均交付失敗，恰好填滿 `unrecorded`。最後未決的 `a` 被省略，然而 [停止收尾](crates/sw-core/src/uart_bridge.rs:4526) 因容量已滿而不記錄其 evidence gap；因恰好沒有第 257 筆 event 缺口，也不會觸發溢位警告。回條只顯示 event 交付缺口，無法追溯另有 RX 前綴未寫入 WAL。這是依程式路徑推導，尚未以新增測試實跑。

確切修法：為未決前綴缺口保留容量，或以有界聚合方式保留不同類型的缺口；容量飽和時仍須明確指出前綴未落 WAL。新增上述恰好達上限及超過上限的受控測試，核對回條、警告與各出口。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

本輪以指定 target 目錄執行 `cargo test -p sw-core --features test-fakes --test rx_reader`：**33 passed**；其中停止測試的預期值限制如 A 所述。未執行完整 pytest、Docker、bundle、Windows 原生或實機測試。工作樹保持乾淨；無法從本環境確認實際模型與推理強度是否符合指定值。

結論：需修正