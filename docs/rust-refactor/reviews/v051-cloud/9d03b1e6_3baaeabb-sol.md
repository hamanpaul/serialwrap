> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-c9524fd-1 | High | 已修 `9d03b1e6` | 0 | 沿用前輪對 TCP、flash、舊 epoch 與 RPC 故障案例的核對；本輪同步判準缺口見 B。 |
| V051-c9524fd-2 | High | 已修 `bb1918ce` | 0 | 沿用前輪對 nonce FSM 與重試清理斷言的核對。 |
| V051-c9524fd-3 | High | 已修 `9d03b1e6` | 0 | 沿用前輪對修前紅燈與 hash 的核對。 |
| V051-bb1918c-1 | High | 已修 `9d03b1e6` | 0 | TCP 在途換人及 flash 入口案例已加入；本輪同步判準缺口見 B。 |
| V051-bb1918c-2 | High | 已修 `9d03b1e6` | 0 | 沿用前輪對初次保留案例修前紅燈的核對。 |
| V051-bb1918c-3 | High | 已修 `9d03b1e6` | 0 | 沿用前輪對 D6 重試歷程與清理斷言的核對。 |
| V051-bb1918c-4 | High | 依裁決不處理 | 0 | 依 11-29 裁決保留兩個注入式前置；`3baaeabb` 已在兩個節點加入指定註解。 |
| V051-9d03b1e-1 | High | 未修 | 1 | 已新增逐 byte 檢查與部分洩漏突變紅燈，但同步屏障不能保證輸入已由 actor 處理，仍可能漏報；見 B-1。 |
| V051-9d03b1e-2 | High | 已修 `3baaeabb` | 0 | 完整 crate 日誌記有 HEAD、乾淨工作樹、命令及檔案 SHA256；與本次 checkout 的檔案雜湊相符。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 逐項處理 finding，提供紅燈或反例 | 部分完成 | 裁決項已處理；[部分 byte 突變日誌](<~/.cache/serialwrap-cargo/v051-i227/evidence/i227-f2/partial-byte-leak-mutation-red.log>)記錄 `0 passed / 1 failed`，但測試仍有 B-1 的時序缺口，回報未列 SPEC-GAP。 |
| 保留既有斷言與 nodeid，不擴大範圍 | 完成 `3baaeabb` | 本輪僅一個 commit，四檔變更；兩個 B 類節點只增加註解，未見既有斷言刪除或節點改名。 |
| finding 對照及可追溯驗收回報 | 完成 `3baaeabb` | 實作者回報有逐項對照；[完整 crate 日誌](<~/.cache/serialwrap-cargo/v051-i227/evidence/i227-f2/full-crates-configured-final-3baaeabb.log>)記錄提交與雜湊。 |
| 兩個 B 類節點依裁決保留注入並註解 | 完成 `3baaeabb` | [session_core_reprobe_p7.rs](crates/sw-core/tests/session_core_reprobe_p7.rs:166) 的兩處只有指定註解變更。 |
| TCP 換人期間逐段驗證零 human TX，並提供部分洩漏紅燈 | 部分完成 | 已記錄 TX 邊界、確認 bytes 入列並提供突變紅燈；但入列與 reader RX 計數不能保證 actor／writer 已處理，見 B-1。未列 SPEC-GAP。 |
| 最終 commit 上執行兩個完整 crate 並留下可追溯日誌 | 完成 `3baaeabb` | 日誌加總為 `sw-core` **1,912 passed、0 failed、1 ignored**；`sw-daemon` **465 passed、0 failed、8 ignored**。日誌時間先於部分洩漏突變日誌。 |
| 僅處理本項，`minicom_router.sh` 留給 i227-i2 | 完成 `3baaeabb` | 本輪 diff 未修改該檔。 |

本次自行定向重跑 TCP 換人節點：**1 passed**。未重跑完整 crate、pytest、Docker、bundle、Windows 原生或實體 UART；審查工作樹維持乾淨。

## B 新發現

**V051-3baaeab-1 [High]** [login_retention_rpc.rs:196](crates/sw-daemon/tests/login_retention_rpc.rs:196) — 零 human TX 的逐段驗收仍有時序漏報，故本項要求尚未完整達成。

新增計數器只證明 `ConsoleInputBytes` 已送入 data lane；`push_rx_barrier` 等待的 `rx_bytes_last_10s` 則讀取共享的 reader 統計。reader 在 [uart_bridge.rs:572](crates/sw-core/src/uart_bridge.rs:572) 更新該統計，之後才在同檔第 600 行把 RX 事件送入 data lane。因此，看到計數增加時，前面的 console 輸入不一定已由 actor 處理；即使 actor 已提交異常 human TX，writer 也可能尚未實際寫出。

具體漏報交錯：B 的第一個 byte 已入列，reader 更新 RX 計數，測試完成零 TX 斷言；接著錯誤實作在 nonce 回應完成前洩漏該 byte，並仍保留完整 B payload 供稍後回放。測試後段只要求完整 B payload 出現在 nonce **命令送出**之後，沒有在 nonce **完成**前再次核對所有位元組，因此這個部分洩漏可逃過斷言。已提供的突變紅燈證明某次排程能抓到洩漏，不能排除上述交錯；本次未以受控實驗重現該交錯。

**確切修法：**以可觀察 actor 已處理各段輸入的屏障取代 reader 統計，並受控結算或觀察這些輸入可能產生的 writer 提交，在釋放 nonce 完成前核對 TX 邊界後沒有任何 human byte。加入受控排程反例：讓部分 byte 的異常 TX 延後到目前斷言之後、nonce 完成之前，證明修正後測試必定轉紅。

## 既有碼待辦（不計入結論）

- `minicom_router.sh` 的等待失敗與最新診斷留給 i227-i2。
- 實作者的 [workspace 日誌](<~/.cache/serialwrap-cargo/v051-i227/evidence/i227-f2/cargo-test-workspace-final-3baaeabb.log>)有 `rpc_self_test_busy_has_zero_probe_tx` 一次失敗：WAL TX 計數預期 2、實際 3。該測試及 writer 不在本輪 diff；本次未獨立重現或確認其根因。

## 對裁決的異議（不計入結論）

無。

結論：需修正