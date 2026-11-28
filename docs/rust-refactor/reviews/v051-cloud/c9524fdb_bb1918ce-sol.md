> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-c9524fd-1 | High | 未修 | 1 | 已補舊 epoch、RPC 開埠／讀取故障及實際 TCP 換人測試；但 flash 案例沒有在途登入，TCP 案例沒有在 probe 期間接線，見 B-1。 |
| V051-c9524fd-2 | High | 已修 `bb1918ce` | 0 | 保留原 nodeid，新增真實 FSM 的錯誤、缺少及正確 nonce 對照；停用 nonce 驗證的突變會使節點轉紅。不過同一修改刪除了原有成功後斷言，見 B-3。 |
| V051-c9524fd-3 | High | 未修 | 1 | explicit／dynamic RPC 已補可核對 hash 的修前紅燈；初次保留 bridge 的核心回歸仍無對應紅燈或 SPEC-GAP，見 B-2。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 三項 finding 與指定交錯案例 | 部分完成 | `bb1918ce` 補充案例；flash、TCP 在途仲裁仍有缺口，見 B-1。 |
| 修前紅燈及可追溯證據 | 部分完成 | RPC 紅燈的測試與 `2dc56e8c` 產品 hash 可核對；核心初次保留案例尚缺，見 B-2。 |
| 保留既有測試及斷言 | 部分完成 | nodeid 保留，但 D6 節點刪除成功後的重試狀態斷言，見 B-3。 |
| 九個裁決節點 | 部分完成 | 九個 nodeid 均有修改前紅燈、完整 crate 綠燈；六個 B 類節點使用虛構錯誤作前置，見 B-4。A 類變更已登錄 [BC-20](contracts/behavior_changes.yaml:352)。 |
| 完整 crate 驗收及可追溯回報 | 完成 `bb1918ce` | 實作者日誌加總為 `sw-core` 1,912 passed、0 failed、1 ignored；`sw-daemon` 463 passed、0 failed、8 ignored。日誌 HEAD 為 `c9524fdb`，修改中的測試檔 hash 與本輪提交可核對；本次未重跑完整 crate。 |
| 範圍限制 | 完成 `bb1918ce` | 本輪沒有修改 `minicom_router.sh`；其工作留待 i227-i2。 |

## B 新發現

**V051-bb1918c-1 [High]** [session_core_login_retention.rs:287](crates/sw-core/tests/session_core_login_retention.rs:287)、[login_retention_rpc.rs:186](crates/sw-daemon/tests/login_retention_rpc.rs:186) — 指定的生命週期及 TCP 仲裁驗收仍不完整。flash 測試使用不啟動登入的 passthrough profile，隨後合成 `LoginFinished`；它無法驗證真正在途 run 的晚到結果。正式 flash 入口會拒絕 command-capable profile，應進一步證明該交錯不可達。TCP 測試則等初次 nonce timeout 結束才讓 A、B 連線；若 probe 在途時真實 TCP accept 錯誤繞過 guard，現有測試仍可通過。  
**修法：**補受控的 probe 在途 TCP accept、換人、TX 禁止及 deferred 回放測試；對 flash 建立真正在途 run 的可達情境，或以入口拒絕及登入路徑證據證明不可達並逐項回報。

**V051-bb1918c-2 [High]** [session_core_login_retention.rs:114](crates/sw-core/tests/session_core_login_retention.rs:114) — 初次保留 bridge 的核心回歸仍沒有可核對的修前紅燈，也未列 SPEC-GAP。新增日誌只重跑 RPC、flash、舊 epoch、TCP 與 I/O 對照；既有 `red-terra-high-medium.log` 中 `bc20_attach_readiness_failure_keeps_bridge` 為通過，不能證明此案例抓到修前缺陷。若這支核心回歸對修前初次保留缺陷不會失敗，現有證據無法發現。  
**修法：**在可核實的 `2dc56e8c` 產品碼上重跑適用的初次保留核心案例，同份日誌保存命令、HEAD、產品及測試 hash 與失敗輸出；無法重建時逐項列 SPEC-GAP。

**V051-bb1918c-3 [High]** [session_core_reprobe_p7.rs:778](crates/sw-core/tests/session_core_reprobe_p7.rs:778) — D6 節點在四次重試失敗後停在 `ATTACHED`，接著另建獨立的 `ActorRig` 測 nonce；原本同一 session 成功後須為 `READY`、清除 `last_error`、將 attempts 歸零、清除 backoff 與 exhaustion 的斷言被刪除。若四次重試後成功卻保留舊 attempts 或 backoff，此節點仍會通過。  
**修法：**保留真實 nonce 對照，並在原有重試歷程成功收尾後恢復上述全部狀態斷言；若需分成兩個 harness，仍須讓原 harness 完成並檢查其成功收尾。

**V051-bb1918c-4 [High]** [session_core_reprobe_p7.rs:175](crates/sw-core/tests/session_core_reprobe_p7.rs:175)、[drain_release.rs:2770](crates/sw-core/tests/drain_release.rs:2770) — 六個 B 類節點改以直接注入 `CUSTOM_PROMPT_TIMEOUT` 進入 `DETACHED`。該字串不由正式登入 FSM 產生，只因符合 `_PROMPT_TIMEOUT` 後綴而觸發重探；因此若正式開埠失敗、讀取失敗或拔除後的狀態不再具備原測試所需條件，這些節點仍可能全綠。這不符合裁決要求使用仍會拆橋的實際途徑維持原測試性質。  
**修法：**逐節點改用可由正式路徑產生的開埠失敗、讀取失敗或拔除前置，保留原斷言；若無法同時建立原本的重探歷史，列 SPEC-GAP 交編排者裁決。

## 既有碼待辦（不計入結論）

`minicom_router.sh` 的等待失敗與最新診斷屬 i227-i2。

本次定向重跑：核心 retention **13 passed**、D6 nonce 節點 **1 passed**、RPC **4 passed**；兩支案例凍結檢查 **86 passed**。未執行完整 pytest、Docker、bundle、Windows 原生或實體 UART 測試；工作樹維持乾淨。

## 對裁決的異議（不計入結論）

無。

結論：需修正