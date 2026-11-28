> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

無。

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| readiness 失敗分類、初次 attach 保留原橋、READY gate 與重試預算 | 完成 `c9524fdb` | [login_fsm.rs](crates/sw-core/src/login_fsm.rs:73)、[session_core.rs](crates/sw-core/src/session_core.rs:6187)。新增核心測試本次重跑 12 passed。 |
| probe／human TX 排他與 deferred 回放 | 部分完成 | guard、回放及定向測試已提交；但設計要求的真實 TCP accept／換人接線測試未找到，見 B-1。 |
| explicit／dynamic RPC、人工操作與 recovery | 部分完成 | [RPC 測試](crates/sw-daemon/tests/login_retention_rpc.rs:45)本次重跑 2 passed；設計要求的開埠／讀取失敗 RPC 對照組未找到，見 B-1。 |
| 拔除、release、flash、shutdown、換 epoch 的晚到結果 | 部分完成 | [生命週期測試](crates/sw-core/tests/session_core_login_retention.rs:203)涵蓋拔除、release、shutdown；flash 使用直接設定狀態，未找到換 epoch 與實際 flash 流程的對照，見 B-1。 |
| D6 三處、原 nodeid、Python 基線及 nonce | 部分完成 | 三處均有修改且 Python 仍精確要求 `DETACHED`；Cargo D6 節點未驗證 nonce，見 B-2。 |
| BC-20、coverage、Linux L1、文件與 changelog | 完成 `c9524fdb` | [BC-20](contracts/behavior_changes.yaml:329)、[coverage](contracts/coverage_map.yaml:153)、[recovery 文件](docs/login-failure-console-recovery.md:1)。diff 未改 Python production code、golden 或案例分母。 |
| 設計第 5 節先紅後綠及可追溯證據 | 部分完成 | 已找到 D6 單一節點紅燈及後續兩項修正紅燈；其餘指定新增測試的修前紅燈未見於提交或回報的證據目錄，見 B-3。 |
| 受影響 crate 既有測試與 L1 | 部分完成 | 實作者已將 9 個與 D6 衝突的既有節點列入 SPEC-GAPS。本次定向重跑 `detached_timeout_error_reattaches`，仍因未產生 `BeginDrain` 失敗；須依現有裁決流程處理，不能自行改斷言。 |

## B 新發現

**V051-c9524fd-1 [High]** [session_core_login_retention.rs:203](crates/sw-core/tests/session_core_login_retention.rs:203)、[login_retention_rpc.rs:45](crates/sw-daemon/tests/login_retention_rpc.rs:45) — 指定的故障與仲裁驗收尚未完整落地，也未列入實作者 SPEC-GAPS。具體而言，flash 測試直接將狀態設成 `Flashing`，沒有經實際 flash 接管；未見換 epoch 後舊結果到達新橋的案例、RPC 開埠／讀取故障對照組，或 p279 整合後經實際 TCP accept 與換人的測試。現有 TCP 測試是 harness 直接投遞 `ConsoleConnected`。因此，例如舊 epoch 的登入結果錯誤解除新橋 guard，或 TCP accept 接線未建立 lease，現有指定測試不一定會紅。  
**修法：**補上上述隔離案例，從實際入口建立狀態，分別斷言橋、guard、狀態與 TX；保留修前紅燈與修後綠燈證據。

**V051-c9524fd-2 [High]** [session_core_reprobe_p7.rs:606](crates/sw-core/tests/session_core_reprobe_p7.rs:606) — D6 明確要求更新後的測試斷言「成功後經 nonce 驗證才 READY」，但此 fixture 沒有設定 `ready_probe`，並在 [第 723 行](crates/sw-core/tests/session_core_reprobe_p7.rs:723)直接注入 `LoginOutcome::Ready`。若 readiness 實作未驗證 nonce 就回 Ready，此節點仍會通過；它不能支撐其註解與 BC-20 對 nonce 的覆蓋宣稱。  
**修法：**保留原 nodeid，加入能實際執行 readiness FSM 的受控 nonce 對照：錯誤或缺少 nonce 不得 READY，正確 nonce 加 prompt 後才 READY，並維持原橋、退避及零 TX 斷言。

**V051-c9524fd-3 [High]** [session_core_login_retention.rs:68](crates/sw-core/tests/session_core_login_retention.rs:68) — 設計第 5 節要求新增回歸先在未修產品碼轉紅。提供的 [修前紅燈目錄](~/.cache/serialwrap-cargo/v051-i227/evidence/i227-i1/)只有 D6 單一節點及後來兩個仲裁修正的紅燈；後者紀錄中其餘 10 個新增核心測試已通過，且產品檔當時的 hash 未記錄。未找到初次保留、explicit／dynamic RPC 等指定案例在未修產品碼上的紅燈，也沒有列為 SPEC-GAPS。故目前不能核實這些回歸確實能抓到修前缺陷。  
**修法：**在可核實的 `2dc56e8c` 產品碼上執行適用的新增回歸，保存同一份 log 中的命令、HEAD、產品與測試檔 SHA256，以及失敗輸出；若無法重建原始修前狀態，逐項列為 SPEC-GAPS 交編排者裁決。

## 既有碼待辦（不計入結論）

工作包第 2 項仍須處理 `minicom_router.sh` 的等待失敗與最新診斷；這是已明確排定的後續範圍。

Windows 原生、實體 UART／DUT 與完整整合 gate 未在本次審查執行。沒有執行完整 pytest、Docker 或 bundle 測試；工作樹仍乾淨。

## 對裁決的異議（不計入結論）

無。

結論：需修正