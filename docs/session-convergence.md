# session 收斂設計（0.5.3，Rust）

本文件是 Rust daemon 的 session 狀態推進規則。規則來源是 rulings v053 的兩節：「同一塊板同一時間只能有一個 handle」（O1～O5）與「收斂規則」（Q1～Q7）。BC-40（issue 384）與 BC-34（issue 412、420）照舊。程式以本文件為準；行為和本文件不同時，以程式錯誤處理。

## 1. 名詞

- **在途工作**：已經開始、還沒有回報終態的工作。包括開埠、落盤、停止（排空）、退休 bridge 的關閉、保管紀錄的關閉、manager 的再解析（`Effect::Reattach`）、登入。
- **靜止**：沒有 worker 在執行、沒有未送達的事件、沒有等待中的 I/O 回條。計時器可以推進到期。
- **欠重開**：裝置還在、session 仍綁著它，但最後一次插回（或 clear）之後還沒有開過埠，而且當下有別的工作擋著，不能立刻開。
- **等待者**：等著回覆的 RPC，例如 `device.attach`、`session.attach`、release、clear、bind、recover。

## 2. 收斂不變式

每個事件處理完之後，下列條件都必須成立：

1. 每個中間狀態（`ATTACHING`、`RECOVERING`）都至少有一個在途工作或一個欠重開，靠它離開。
2. 每個等待者都掛在一個在途工作上。在途工作結算時，掛在它上面的等待者一起回覆。
3. 欠重開只在「沒有任何在途工作」時才執行，而且只執行一次。

違反第 1 點會造成 Q1（停在中間狀態），違反第 2 點會造成 Q2（等待者永遠收不到回覆），違反第 3 點會造成 Q3／Q5（同時兩個 handle，或者重開次數不對）。前兩輪審查找到的缺陷都屬於這三類，見第 6 節。

## 3. actor（`SessionCore`）的在途標記與等待者

「保證推進者」指的是：標記存在時，哪個事件一定會到、並且清掉它。

| 標記 | 種類 | 設定 | 清除 | 保證推進者 |
|---|---|---|---|---|
| `open_real_path` | 在途：一般開埠 | `device_attached`、`attach_request`、`recover`、`reprobe_tick`、`request_reattach` 之後的開埠、退休回條後的重開 | `BridgeOpened`（任何結果） | 開埠工作一定回報 `BridgeOpened` |
| `custody_opening`＋`external_attach` | 在途：保管開埠（`ClaimCustody`） | `custody_open_effect` | `BridgeOpened` | 同上 |
| `external_attach`（只有它） | 在途：本 session 擁有、還沒交給 bridge 的保管紀錄（出生即接管、`AcceptCustody`、W6 等 offer） | `init_external_attach`、`accept_custody`、`begin_external_attach` | 保管開埠的 `BridgeOpened`、`CustodyClaimed`、`CustodyTerminal` | 帳本：worker 收尾時一定送 `CustodyOffer` 或 `CustodyTerminal`；送不進去時由 `CustodyPoll` 補收 |
| `external_offer_pending` | `external_attach` 的子狀態（W6 等 offer） | `begin_external_attach` | `custody_offer`、`custody_terminal` | 同上 |
| `PendingCommit::Attach` | 在途：開埠成功、落盤中 | `device.attach` 開埠成功 | `StateCommitted` | 落盤工作一定回報 |
| `pending_attach` | **等待者**（attach RPC） | `attach_request` 送出開埠時 | 開埠終態、落盤回條、佔位退休、停止 | 掛在 `open_real_path`／`PendingCommit::Attach` 上；見第 5.2 節 |
| `pending_open_stop` | 在途：開埠在途時開始的停止 | `begin_stop`（有開埠在途，或 release／shutdown 等退休 bridge） | `try_converge` → `finish_pending_open_stop` | 等的那些在途工作的終態 |
| `stop` | 在途：有 bridge 的停止 | `begin_stop`（有 bridge） | `worker_stopped` | IoWorker 一定回報 `WorkerStopped`；逾時由 `DrainTimeout` 標記 `drain_stalled` |
| `retired_drains` | 在途：退休 bridge 或保管紀錄的關閉 | `retire_opened_bridge`、保管取消 | `WorkerStopped`、`CustodyTerminal`（`closed:true` 移除；`closed:false` 轉失敗並永久保留，見 D1 iii） | IoWorker／帳本回條 |
| `bind_waits` | 等待者（bind） | bind 遇到在途工作 | `resume_bind_waits`、`fail_bind_waits` | `retired_drains` 清空或失敗 |
| `open_removal` | 開埠在途時收到拔除或清單判定消失（O2、O5） | `note_open_removal`、`device_attached`（在途開埠的路徑已不是目前路徑） | `finish_open_removal`（在途結算時）、`begin_stop`、`apply_bind` | 在途開埠的終態 |
| `open_cancel_cause_pending`、`rebound_absorb_attach`、`attach_seen_during_open_stop` | issue 384 的事件先後記錄，不是在途工作 | 見程式註解 | 見程式註解 | 不需要推進 |
| `reattach_pending` | 在途：manager 再解析（`Effect::Reattach`） | `request_reattach` | `DeviceAttached`、`begin_external_attach` 受理或拒絕、停止 | manager 一定以 `DeviceAttached`、`BeginExternalAttach`、`AcceptCustody` 之一回應；被拒時轉回欠重開（第 5.3 節） |
| `owed_reopen`（合併後） | **欠重開** | 見第 5.1 節 | `converge` 執行或取消 | `converge` 每個事件都會檢查 |
| `login_run` | 在途：登入 | 開埠成功 | `LoginFinished` | 登入工作一定回報；逾時由 FSM 計時器處理 |
| `pending_not_found_retry` | issue 300 重試的身分 | NotFound 後的重試開埠 | 重試終態、停止、拔除 | 重試計時器；計時器到期才開埠 |

### 3.1 合併前與合併後

| 合併前 | 合併後 | 理由 |
|---|---|---|
| `reattach_after_settle`（O3：在途結算後再解析） | `owed_reopen = Some(OwedReopen::Reattach)` | 兩者都表示「在途工作清掉之後欠一次重開」，差別只在重開走哪條路 |
| `reopen_after_retired`（DR-8：退休回條後直接以目前路徑開） | `owed_reopen = Some(OwedReopen::Direct)` | 同上 |
| `finish_pending_open_stop` 的 Clear＋插回、`worker_stopped` 的拔除＋插回、W6 被拒 | 同一個 `owed_reopen` | 停止、clear、拔除不再各自決定何時重開 |
| `resume_after_removal`、`retired_drain_receipt`／`try_converge` 的重開分支 | `converge` | 單一的執行點 |
| `pending_attach` 同時算在途與等待者 | 只算等待者，必須掛在在途開埠上 | 等待者不得比它等的工作活得久（V053-decd40e-1） |

`OwedReopen::Direct` 和 `OwedReopen::Reattach` 合用一個欄位，同一時間只會有其中一種。兩者並存時取 `Reattach`：插回或 clear 之後要交給 manager 再解析，`Direct` 是它的子集。

## 4. manager（`SessionManager`）的在途標記

| 標記 | 種類 | 設定 | 清除 | 保證推進者 |
|---|---|---|---|---|
| `inflight[by_id]`（`AttachOp`） | 在途：attach 作業 | `spawn_attach_with` | `finish_worker_op`（比對 `Arc` 身分）、`update_devices` 的未消費預開、`close_parked_for_bind` | attach worker 執行緒一定走到 `finish_worker_op_and_respawn` |
| `AttachOp::cancelled` | 作業已取消 | 改指、拔除、release、shutdown、bind | 不清除（作業結束即丟棄） | 作業的檢查點 |
| `AttachOp::device_gone` | 因裝置離線而取消 | `update_devices`、`detach_by_id(Removed)` | 不清除 | — |
| `AttachOp::respawn` | 離線取消後裝置已插回，收尾時要重起 | `respawn_after_gone_op` | 收尾時讀取 | `finish_worker_op` |
| `AttachOp::reattach_waiting` | 作業在途期間收到 `Effect::Reattach`，還沒有被取用 | `spawn_attach_with(after_clear)` | `reattach_existing` 讀取 session 狀態時；外部 attach 被受理時（合併後） | `finish_worker_op` |
| `AttachOp::external_accepted` | （合併前）外部 attach 已受理 | `reattach_existing` | 不清除 | **刪除**，見第 6 節 V053-decd40e-4 |
| `AttachOp::parked`、`preopened` | 未消費的預開 handle | 佔位退休落盤失敗 | `spawn_attach_with`／bind 取走、`update_devices` 關閉、shutdown 關閉 | 下一次 attach、拔除或 shutdown |
| 帳本 `Opening` | 在途：開埠中，還沒有 handle | `register_*` | 開埠成功轉 `Taken`／`Held`、失敗以 NoHandle 結算 | 登記者在下一個檢查點 |
| 帳本 `Taken`／`Held`／`Bridged`／`BridgeDraining`／`Closing` | handle 在某個持有者手上 | 見 `custody.rs` | 回條 | 持有者 |
| 帳本 `CloseFailed` | 關閉失敗，永久阻擋（D1 iii） | 關閉回條 `closed:false` | 不清除 | 需要人處理 |
| `settling`（名稱等待，BC-34 H1） | 等名稱集合穩定 | `update_devices` | 穩定、3 秒上限、裝置消失、手動 attach | 下一次 `update_devices` 或期限 |
| `recheck_names` | 偵測作業期間出現宣告名稱，作業結束後再判斷 | `update_devices` | `finish_worker_op` 之後 | 作業收尾 |
| `unconfirmed_closes` | by_id 有未確認關閉的 handle | 關閉回條 `closed:false` | 不清除（D1 iii） | 需要人處理 |

manager 的單一收尾點是 `finish_worker_op`。作業結束時是否要重起一個，只在這裡決定：

```
重起 = (device_gone 且 respawn) 或 reattach_waiting
```

`reattach_waiting` 在兩個地方被取用並歸零：一是 `reattach_existing` 讀取 session 狀態時，二是外部 attach 被 actor 受理時。歸零之後才到的 `Effect::Reattach` 會重新設成 true，收尾時重起。

## 5. 單一結算函式 `converge`

`SessionCore` 的事件分派在處理完每一個 mailbox 項目後，都會呼叫 `converge(now)`。這個位置原本呼叫的是 `settle_open_removal`。停止、clear、改指、拔除、開埠終態、落盤回條、排空回條、保管終態都不另外寫收尾，只更新各自的標記，下一步由 `converge` 決定。

```
converge(now):
  1. 拔除標記：open_removal 存在、沒有開埠在途 → finish_open_removal（O2、O3）
  2. 等待者：pending_attach（不是佔位）而它等的開埠已不在途
            （open_real_path 為空、沒有落盤中的 attach）→ 回覆 SESSION_RECOVERING（Q2）
  3. 欠重開：
     a. 取消：RELEASED、FLASHING、shutdown 中、裝置不在、已有 bridge → owed_reopen = None
     b. 等待：開埠在途、停止中、retired_drains 不空、bind_waits 不空、未確認關閉、
              交接凍結、manager 再解析在途（reattach_pending）→ 保留，下次再看
     c. 執行：Reattach → request_reattach（ATTACHING、reattach_pending、Effect::Reattach）
              Direct   → 以 known_real_path 開埠（ATTACHING、open_real_path）
              執行後 owed_reopen = None
```

### 5.1 設定欠重開的地方（全部）

| 事件 | 條件 | 種類 |
|---|---|---|
| 開埠在途時拔除再插回（O3） | `finish_open_removal` 時 `replugged` 且裝置在 | Reattach |
| 開埠在途的停止期間拔除再插回 | `finish_pending_open_stop`，kind 為 Removed 或 Clear，期間收到插回 | Reattach |
| **一般 `READY`／`ATTACHED` 的拔除排空期間插回（BC-45）** | `worker_stopped` 的 Removed，期間收到插回 | Reattach |
| `device_attached`、`reprobe_tick`、`recover`、`session.attach` 撞上 `retired_drains`（DR-8 單次在途） | 沒有 bridge、`retired_drains` 不空 | Direct |
| recover 撞上已發 `ClaimForStop` 的保管紀錄 | `external_claimed` | Direct |
| clear 收尾後 manager 的再解析被拒（W6 `BeginExternalAttach` 因在途工作被拒） | `reattach_pending` 且狀態 `ATTACHING` | Reattach |

`session.attach` 撞上 `retired_drains` 時原本只把狀態改成 `ATTACHING`，沒有任何人會再推進（第 6 節的已知項目 B）。合併後與 `device_attached` 相同，設 `Direct`。

### 5.2 等待者的回覆

`pending_attach` 只是等待者。它等的開埠結算時，依結算的種類回覆：

| 結算 | 回覆 |
|---|---|
| 開埠成功、落盤成功 | 原本的成功回覆 |
| 開埠失敗 | 原本的失敗回覆（ATTACH_FAILED、DEVICE_STILL_HELD 等） |
| 停止接管了這次開埠（release、shutdown、clear、拔除、改指、bind） | `begin_stop` 建立 `pending_open_stop` 時立即回覆 `SESSION_RECOVERING`，不限停止種類（與落盤中的 attach、Python `attach_device:3581-3631` 相同） |
| 其他：開埠已不在途，而等待者還在 | `converge` 第 2 步回覆 `SESSION_RECOVERING` |

### 5.3 manager 再解析的回應

`request_reattach` 送出 `Effect::Reattach` 之後，manager 有三種回應：

1. `DeviceAttached`：actor 開埠。
2. `BeginExternalAttach`（fallback session 的 W6 再偵測）：受理時記下 token，等 offer；**拒絕時**，如果狀態是 `DETACHED`，或者是 `ATTACHING` 而且 `reattach_pending`，就清掉 `reattach_pending`、設 `owed_reopen = Reattach`。在途工作（例如退休的 bridge）結算後，由 `converge` 再要求一次。
3. `AcceptCustody`：actor 以 `ClaimCustody` 開埠。

manager 端：`reattach_existing` 的開埠失敗之後，只有在作業仍然有效（`still_valid`）時才補送 `DeviceAttached`。作業如果已經因改指、拔除、release 或 shutdown 取消，就不補送：改指依 BC-40 不自動開新路徑；拔除後的插回由 `respawn` 在 `finish_worker_op` 接回。

### 5.4 Q7：移除前比對 token

帳本 `Opening` 紀錄與作業表項目一律比對身分之後才移除：

- `finish_worker_op`：比對 `Arc` 身分（issue 420 已修，見 8ce77096）。
- `update_devices` 的未消費預開、`close_parked_for_bind`：只移除 token 等於該作業 `token` 的 `Opening`。

## 6. 已知缺陷對照

| 編號 | 違反 | 根因（以本設計的語言描述） | 修法 |
|---|---|---|---|
| V053-decd40e-1 | Q2、Q4 | `pending_attach` 被停止接管後沒有回覆，又被當成開埠在途，擋住之後所有開埠 | 5.2：`begin_stop` 不限種類回覆；`converge` 第 2 步兜底 |
| V053-decd40e-2 | Q1 | clear 收尾後的再解析被 W6 拒絕，`reattach_pending` 又讓 `resume_after_removal` 把欠重開判為已被取代 | 5.3：拒絕時轉回欠重開 |
| V053-decd40e-3 | Q6 | `reattach_existing` 開埠失敗後不檢查作業是否有效就補送 `DeviceAttached` | 5.3 manager 端 |
| V053-decd40e-4 | Q1 | `external_accepted` 單調為真，壓掉之後才到的 `reattach_waiting` | 第 4 節：刪除 `external_accepted`，受理時歸零 `reattach_waiting` |
| A（BC-45） | Q5 | 一般拔除排空期間插回，`DeviceAttached` 在 `RECOVERING` 被忽略 | 5.1：排空期間記下插回，`worker_stopped` 設欠重開 |
| B | Q1 | `session.attach` 撞上 `retired_drains` 只改狀態為 `ATTACHING`，沒有欠重開 | 5.1：設 `Direct` |
| C | Q7 | `update_devices` 的未消費預開與 `close_parked_for_bind` 不比對 token 就移除 `Opening` | 5.4 |

## 7. 驗證：有界窮舉

驗收以窮舉為準（rulings v053「收斂規則」最後一段）。兩支測試都在 `crates/sw-core/tests/v053_convergence.rs`。

### 7.1 actor 層：`v053_convergence_actor_exhaustive`

- **測試台**：`CoreHarness`。測試代替 manager 與 executor，所有非同步回應都是待送達項目，由窮舉決定先後：開埠（`OpenBridge`、`ClaimCustody`）、排空回條（`BeginDrain`）、落盤（`Persist`）、manager 再解析（`Reattach`）、W6 保管工作、登入。
- **動作**：
  - 送達任一待送達項目，並枚舉結果：開埠 Ok／Cancelled／NotFound／其他失敗／CloseBlocked；回條 closed:true／false；落盤成功／失敗；再解析走 yaml-target（`DeviceAttached`）或 W6（`BeginExternalAttach` → offer／terminal）；登入 READY／NotReady。
  - 外部事件：拔除、只有清單判定消失、插回同路徑、插回新路徑、改指、clear、recover、`recover --force`、`session.attach`、`device.attach`、release、shutdown、bind。
  - 計時器推進超過所有期限。
- **起點**：`READY`、`ATTACHED`、`DETACHED`（在線與離線）、`RELEASED`，以及各來源的開埠在途：熱插、`session.attach`、`device.attach`、落盤中的 `device.attach`、recover、bind、黏著重開、issue 300 重試、出生即接管、W6 外部保管。
- **搜尋**：依深度 BFS。每個節點從起點重播，以「actor 在途標記快照＋測試台待送達項目」去重。BFS 給出的就是最短順序。
- **檢查**：Q3 每一步都檢查；重複回覆每一步都檢查。Q1、Q2、Q4、Q5、Q6 在靜止時檢查：待送達項目清空、計時器推進到不再產生新工作。到深度上限的節點，以預設結果推進到靜止之後再檢查。
- **違反類別**：Q 編號＋終態簽章。每類只保留第一條（最短）順序。

### 7.2 manager 層：`v053_convergence_manager_exhaustive`

- **測試台**：`ManagerRig`，真的 `SessionManager`，加上可暫停開埠的假裝置與既有的暫停點：`block_open`、pre-take hook、`external_attach_pre_register_hook`、`finish_attach_op_pre_lock_hook`。
- **乘積**：來源（熱插、`device.attach`、issue 300、出生即接管、黏著重開、W6 外部保管、未消費預開）× 停住的位置 × 期間的事件（拔除、插回同路徑、插回新路徑、改指、clear、release、shutdown、bind）× 放行後開埠的結果（成功、NotFound）。
- **靜止**：作業表為空、沒有被扣住的暫停點、actor 屏障（`GetState`）已過。輪詢加期限只當安全網，不作判定。
- **檢查**：同時開啟的 handle 數 ≤ 1（Q3）；靜止時作業表為空、帳本只剩存活 bridge 的紀錄（Q4）；狀態不是 `ATTACHING`／`RECOVERING`（Q1）；改指後不開新路徑（Q6）；插回後恰好重開一次（Q5）；先登記的 `Opening(T)` 在別的作業收尾後仍在（Q7）。

### 7.3 沒有涵蓋的部分

窮舉的範圍與深度、各層節點數、執行時間和沒有涵蓋的部分，寫在 `v053_convergence.rs` 的模組說明。第 6 節的七項都必須在未修的程式上被窮舉找到。
