> 審查者：claude-opus-5-5（擁有者 2026-12-05 指定，sonnet 實作／opus 審查）

審了 959bdcc5..ac9e5f39 這兩個 commit，沒有 High／Medium，可以放行。兩個 commit 只改測試支援碼。我另外單一行程重量了 thread 尖峰：`command_exec` 從實作者量的基準 5,192 條降到 175 條，562 支全過。

## A 前輪 finding 核對

無（無前輪報告）。

## C 完整性核對

這次的回報節錄只有「等待 monitor」一句，沒有前後對照表、SPEC-GAPS 或 `REMAINING` 行。下表改用實作者工作樹的 `target/r2f2/h4t-logs/`（log 標頭有 HEAD SHA 與工作樹乾淨的紀錄）和我自己的實跑來核對。

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1. 量基準：`command_exec` 單份尖峰與名稱分布 | 完成（基準為 959bdcc5） | `base-command_exec-threads.peak.txt`：尖峰 5,192，分布為 sess 1959、rx 979、op-s 909、op 909、cons 192、human 148 |
| 2. 查明各類 thread 為什麼不結束 | 完成 15503b4f、ac9e5f39 | 寫在 commit 訊息裡，我讀碼核對過都成立：<br>• actor 自己持有 mailbox 的 sender，只有 `Shutdown` 走完才會結束<br>• op lane、rx reader、human-tx、job queue 都由 executor 持有<br>• ConsoleHub 只有 `shutdown()` 才會結束<br>• `SessionManager::shutdown` 不結束 DETACHED／RELEASED 的 actor<br>• `Schedule` 輪詢 thread 等的 FakeClock 不再前進<br>• EventEngine 的 dispatcher／matcher 只有 `stop` 才會結束<br>• `RigExec` 的 `BeginDrain` 沒有卸除 OpRunner，與產品 `session_manager.rs:6665` 不一致 |
| 3. `ActorRig`／`ManagerRig`／`ServiceRig` 等支援型別加收尾 | 完成 15503b4f、ac9e5f39 | 已加收尾：`ActorRig`、`ManagerRig`、`ServiceRig`（含 `with_flash`）、`FlashRig`，以及兩個 issue311 測試檔各自的 `EventRig`。`CoreHarness`、`HubHarness` 本來就有 `Drop`。<br>• 產品碼：`git diff 959bdcc5 ac9e5f39 -- crates/*/src` 沒有差異。<br>• 斷言：沒有改任何斷言或預期。<br>• 未使用 `exit`、`forget`，也沒有降低並行度。 |
| 3a. unwind 安全、等待有上限 | 完成 | • `ActorRig::drop` 整段包在 `catch_unwind` 內。<br>• `teardown_actor` 送出上限 200 ms，總等待 1 s。<br>• `teardown_manager` 在 helper thread 執行並 `catch_unwind`；呼叫端最多等 300 ms，helper 在背景用 1 s 期限收完。<br>• `EventRig` 的 `engine.stop` 期限 1 s，做法與既有的 `event_rpc.rs:75` 相同；`stop` 內只用 `unwrap_or_else(into_inner)`，不會 panic。 |
| 4. 修後再量：`command_exec` 低於 1,000；sw-daemon 尖峰最高的 2 支前後數字 | 完成 | • 實作者：`command_exec` 5,192 → 188（after3）、196（a-core）；`dispatch` 3,211 → 722；`issue311_secret_echo` 767 → 502；`lease_selftest` 2,155 → 1,992（只有 15503b4f）→ 38（ac9e5f39）。<br>• 我在 ac9e5f39 單一行程重量：`command_exec` 175，562 支全過；`lease_selftest` 39，34 支全過；`dispatch` 650，240 支全過、1 ignored。 |
| 5. 驗收 | 完成 | • sw-core 在 ac9e5f39（`final-accept-swcore.log`）有 1 支紅：`login_quiet::p287_rx_then_success_clears_never_rx_detail`。這是起點就有的偶發：同機交錯 A/B 各 116 次，基準 4 次失敗、HEAD 3 次（`p287-ab.tsv`）。<br>• sw-daemon 整套在 15503b4f 有 32 個 `test result: ok`，沒有 FAILED；ac9e5f39 在依序 A/B 中每輪的失敗都在不同的 binary，基準那一側也會出現，對照見 `seq-summary.txt`。<br>• gates 與 policy（`--pr-labels release:0.5.1`）在 ac9e5f39 都是 rc=0（`fin-gates.log`、`fin-policy.log`）。<br>• Windows GNU check 與 clippy 的 log 只涵蓋 15503b4f；我在 ac9e5f39 補跑 `-p sw-core -p sw-daemon --tests --features test-fakes`，兩者 rc=0，本輪改動的行沒有新警告。 |

規則／情況表：這一項的 brief 沒有附表，也沒有新增測試，不適用。

## B 新發現

沒有 High／Medium。

- **V051-ac9e5f3-1 [Low] `crates/sw-core/tests/support/mod.rs:3129`、`crates/sw-daemon/tests/support/service_rig.rs:464`**
  - 問題：`teardown_manager`、`teardown_manager_inner` 和三個期限常數在兩個 crate 各複製一份。之後改其中一份（例如調整期限或補收尾步驟）時，另一份容易被漏改。
  - 情況：目前沒有具體的失敗情境。
  - 修法：在兩處註解互相標明對方位置；或讓 sw-daemon 的 support 以 `#[path]` 共用同一個檔案。

- **V051-ac9e5f3-2 [Low] `crates/sw-core/tests/support/mod.rs:3129`**
  - 問題：helper 在呼叫端放手後，最多還會持有 `Arc<SessionManager>` 約 1 s，並繼續對舊 manager 的 actor 補送 `Shutdown`。有兩處測試會「丟棄舊 rig 後立刻用同一個 fs／serial 重建」：`session_manager.rs:2144` 的 `current = current.restart()`，以及 `dispatch.rs:4157` 的 `i281_restart`。理論上舊 manager 的停止序可能與新 rig 重疊。
  - 情況：沒有觀察到失敗。我在 ac9e5f39 實跑 `session_manager` 3/3 全過，`dispatch` 1/1 全過，都沒有任何 `h4t:` 逾時訊息。另一處 `test_empty_manager_shutdown_drop_releases_dependencies` 依賴 drop 後 500 ms 內釋放 `Arc`，正常情況下 helper 只需數毫秒。
  - 修法（選擇性）：在兩個函式的文件註解寫明「呼叫端返回時 manager 可能仍在背景收尾；需要同步的測試應先自行呼叫 `mgr.shutdown`」。

- **V051-ac9e5f3-3 [Low] `crates/sw-core/tests/support/mod.rs:3288`**
  - 問題：`ManagerRig::startup_commit_failure` 直接回傳 `Arc<SessionManager>`，沒有經過 `ManagerRig` 的 `Drop`；`custody.rs`、`drain_release_e2e.rs`、`mailbox.rs`、`session_core.rs`、`session_manager.rs` 也有直接呼叫 `SessionManager::new`／`spawn_actor` 的地方。這些 manager 不會被收尾。
  - 情況：影響很小，這幾支 binary 修後尖峰都在 271 以下（`session_manager` 271、`custody` 43）。不構成 scope 缺項。
  - 修法：之後若要再壓低，可改回傳一個帶 `Drop` 的包裝型別。

## 既有碼待辦（不計入結論）

- `login_quiet::p287_rx_then_success_clears_never_rx_detail` 是起點就有的偶發。同機交錯 A/B 各 116 次，基準 4 次失敗、HEAD 3 次；基準與 15503b4f 也都各出現過。建議加入具名重跑清單。
- 依序 A/B 中出現過的既有偶發，基準與 HEAD 兩側都有：
  - `daemon_process::wal_dir_readonly_at_start_blocks_login_probe`：用真 `DaemonProc`，不經過本輪改的 rig。
  - `issue311_window_regression::issue312_parallel_attach_uses_actor_accepted_password_profile`。
  - `issue311_secret_echo::issue311_login_prompt_prefix_overlapping_secret_does_not_timeout`。

## 對裁決的異議（不計入結論）

無

結論：可放行
