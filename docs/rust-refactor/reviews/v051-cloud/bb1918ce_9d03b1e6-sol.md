> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-c9524fd-1 | High | 已修 `9d03b1e6` | 0 | 已新增真實 TCP accept／換人及 flash 入口測試；前輪要求的舊 epoch、RPC 故障對照由 `bb1918ce` 補齊。新增 TCP 測試另有判準缺口，見 B-1。 |
| V051-c9524fd-2 | High | 已修 `bb1918ce` | 0 | 保留 nodeid，加入真實 nonce FSM 對照；`9d03b1e6` 恢復原重試歷程的成功清理斷言。 |
| V051-c9524fd-3 | High | 已修 `9d03b1e6` | 0 | 初次保留核心案例已有可核對產品與測試 hash 的修前紅燈；explicit／dynamic RPC 紅燈亦已提供。 |
| V051-bb1918c-1 | High | 已修 `9d03b1e6` | 0 | 補上 probe 在途 TCP 換人，以及實際 flash 入口拒絕 command-capable 登入中的 session。TCP 測試的新判準缺口見 B-1。 |
| V051-bb1918c-2 | High | 已修 `9d03b1e6` | 0 | 初次保留案例在 `2dc56e8c` 產品碼上轉紅；日誌中的核心產品與測試 hash 可對照 commit。 |
| V051-bb1918c-3 | High | 已修 `9d03b1e6` | 0 | 原 harness 完成同一重試歷程，恢復 READY、錯誤、attempts、backoff 與 exhaustion 斷言；另有清理突變紅燈。 |
| V051-bb1918c-4 | High | 未修 | 1 | 四個節點已改用 UART 錯誤路徑；另外兩個仍注入正式 FSM 不產生的 `CUSTOM_PROMPT_TIMEOUT`。實作者已逐項列為 SPEC-GAP，尚待編排者裁決。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 三項 finding、故障及仲裁案例 | 部分完成 | 舊 epoch、RPC 故障、flash 入口和 TCP 在途換人均有案例；TCP 零 TX 判準仍有 B-1 缺口。 |
| 修前紅燈與可追溯證據 | 完成 `9d03b1e6` | [初次保留紅燈](<~/.cache/serialwrap-cargo/v051-i227/evidence/i227-f1-round2/initial-retention-2dc-red.log>) 與 [RPC 紅燈](<~/.cache/serialwrap-cargo/v051-i227/evidence/i227-f1/red-2dc/login_retention_rpc_red.log>) 記錄了命令、HEAD、hash 與失敗。 |
| 保留既有斷言及 nodeid | 部分完成 | D6 清理斷言已恢復；九個裁決節點均保留，但其中兩個 B 類節點的正式前置仍列 SPEC-GAP，見 A。 |
| 九個節點的分類及 BC-20 登錄 | 部分完成 | 三個 A 類期望已登錄 BC-20；四個 B 類節點改用 UART 錯誤路徑。兩個 B 類節點的正式前置缺口已列 SPEC-GAP 並附理由。 |
| finding 對照與驗收回報 | 部分完成 | 回報有對照表及 SHA；完整 crate 日誌無法充分連結最終提交，見 B-2。 |
| 兩個完整 crate、0 failed | 部分完成 | 日誌加總為 `sw-core` 1,912 passed／1 ignored、`sw-daemon` 465 passed／8 ignored，均 0 failed；執行時的檔案身分仍缺可追溯證據，見 B-2。 |
| 本項範圍 | 完成 `9d03b1e6` | 本輪未修改 `minicom_router.sh`；該項留待 i227-i2。 |

## B 新發現

**V051-9d03b1e-1 [High]** [login_retention_rpc.rs:321](crates/sw-daemon/tests/login_retention_rpc.rs:321) — 在途 TCP 測試只檢查 UART 中是否出現**完整**的 `A_MARK` 或 `B_MARK`，未證明 probe 期間零 human TX。例如 A 的第一個 byte 提前送出、其餘 bytes 在斷線時丟棄，完整標記不會出現，測試仍可通過；這違反本項指定的禁止 TX 驗收，且未列 SPEC-GAP。現有突變紅燈只能證明整段標記提前送出時會失敗。  
**修法：**在確認 probe 已送出後記錄 UART TX 邊界，受控確認 A、B 輸入已進入 daemon，逐段斷言 probe 完成前沒有任何 human 位元組寫入；加入「只洩漏部分 bytes」的突變或反例，證明測試會紅。

**V051-9d03b1e-2 [High]** [完整 sw-core 日誌](<~/.cache/serialwrap-cargo/v051-i227/evidence/i227-f1-round2/full-sw-core-final.log>)、[完整 sw-daemon 日誌](<~/.cache/serialwrap-cargo/v051-i227/evidence/i227-f1-round2/full-sw-daemon-final-with-prereqs.log>) — 兩份完整驗收日誌沒有執行時 HEAD、產品檔或測試檔 hash；日誌時間均早於 `9d03b1e6`。雖然更早的 collection 日誌記有與最終測試檔相符的 hash，但中間曾執行產品碼突變測試，無法由這些紀錄確認完整 crate 執行當下已還原為提交內容。完整驗收因此只能確認某次測試 0 failed，不能追溯到要求的 commit；此缺口未列 SPEC-GAP。依完整性核對要求，這項部分完成列為 High。  
**修法：**在最終提交上重跑兩個完整 crate，將命令、HEAD、工作樹狀態或相關產品與測試檔 hash，以及完整結果寫入同一份可核對日誌；若無法重建，列 SPEC-GAP 附理由交編排者裁決。

本次定向重跑：TCP 在途換人 **1 passed**、flash 入口 **1 passed**、D6 **1 passed**、G15 **7 passed**。未重跑完整 crate、pytest、Docker、bundle、Windows 原生或實體 UART；工作樹維持乾淨。

## 既有碼待辦（不計入結論）

`minicom_router.sh` 的等待失敗與最新診斷屬 i227-i2。

## 對裁決的異議（不計入結論）

無。

結論：需修正