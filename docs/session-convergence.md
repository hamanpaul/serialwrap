# session 收斂設計（0.5.3，Rust）

本文件是 Rust daemon 的 session 狀態推進規則。規則來源是 rulings v053 的兩節：「同一塊板同一時間只能有一個 handle」（O1～O5）與「收斂規則」（Q1～Q7）。BC-40（issue 384）與 BC-34（issue 412、420）照舊；本文件的可觀察差異登記為 BC-45。程式以本文件為準；行為和本文件不同時，以程式錯誤處理。

## 1. 名詞

- **在途工作**：已經開始、還沒有回報終態的工作。包括開埠、落盤、停止（排空）、退休 bridge 的關閉、保管紀錄的關閉、manager 的再解析（`Effect::Reattach`）、登入。
- **靜止**：沒有 worker 在執行、沒有未送達的事件、沒有等待中的 I/O 回條。計時器可以推進到期。
- **欠重開**：裝置還在、session 仍綁著它，但最後一次插回（或 clear）之後還沒有開過埠，而且當下有別的工作擋著，不能立刻開。
- **等待者**：等著回覆的 RPC，例如 `device.attach`、`session.attach`、release、clear、bind、recover。

## 2. 收斂不變式

每個事件處理完之後，下列條件都必須成立：

1. 每個中間狀態（`ATTACHING`、`RECOVERING`）都至少有一個在途工作或一個欠重開，靠它離開。
2. 每個等待者都掛在一個在途工作上。在途工作結算時，掛在它上面的等待者一起回覆；在途工作已知不會結算（停止已逾時、關閉未確認）時，等待者立即回覆。
3. 欠重開只在「沒有任何在途工作」時才執行，而且只執行一次。

違反第 1 點會造成 Q1（停在中間狀態），違反第 2 點會造成 Q2（等待者永遠收不到回覆），違反第 3 點會造成 Q3／Q5（同時兩個 handle，或者重開次數不對）。前兩輪審查找到的缺陷都屬於這三類，見第 6 節。

## 3. actor（`SessionCore`）的在途標記與等待者

「保證推進者」指的是：標記存在時，哪個事件一定會到、並且清掉它。

| 標記 | 種類 | 設定 | 清除 | 保證推進者 |
|---|---|---|---|---|
| `open_real_path` | 在途：一般開埠 | `device_attached`、`attach_request`、`recover`、`reprobe_tick`、`request_reattach` 之後的開埠、欠重開 `Direct` 的重開 | `BridgeOpened`（任何結果） | 開埠工作一定回報 `BridgeOpened` |
| `custody_opening`＋`external_attach` | 在途：保管開埠（`ClaimCustody`） | `custody_open_effect` | `BridgeOpened` | 同上 |
| `external_attach`（只有它） | 在途：本 session 擁有、還沒交給 bridge 的保管紀錄（出生即接管、`AcceptCustody`、W6 等 offer） | `init_external_attach`、`accept_custody`、`begin_external_attach` | 保管開埠的 `BridgeOpened`、`CustodyClaimed`、`CustodyTerminal` | 帳本：worker 收尾時一定送 `CustodyOffer` 或 `CustodyTerminal`；送不進去時由 `CustodyPoll` 補收 |
| `external_offer_pending` | `external_attach` 的子狀態（W6 等 offer） | `begin_external_attach` | `custody_offer`、`custody_terminal` | 同上 |
| `PendingCommit::Attach` | 在途：開埠成功、落盤中 | `device.attach` 開埠成功 | `StateCommitted` | 落盤工作一定回報 |
| `attach_failed_commit`（佇列） | 在途：attach 開埠失敗後的落盤（可以同時有多筆） | 開埠失敗且需要落盤 | 對應的 `StateCommitted` | 落盤工作一定回報 |
| `pending_bind_commit` | 在途：bind 的落盤 | `apply_bind` | `StateCommitted` | 落盤工作一定回報 |
| `pending_attach` | **等待者**（attach RPC） | `attach_request` 送出開埠時 | 開埠終態、落盤回條、佔位退休、停止接管 | 掛在 `open_real_path`／`PendingCommit::Attach` 上；見第 5.2 節 |
| `pending_open_stop` | 在途：開埠在途時開始的停止 | `begin_stop`（有開埠在途，或 release／shutdown 等退休 bridge） | `try_converge` → `finish_pending_open_stop` | 等的那些在途工作的終態；逾時由 `DrainTimeout` 標記 `drain_stalled` |
| `stop` | 在途：有 bridge 的停止 | `begin_stop`（有 bridge） | `worker_stopped` | IoWorker 一定回報 `WorkerStopped`；逾時由 `DrainTimeout` 標記 `drain_stalled` |
| 停止的等待者（`pending_open_stop`／`stop` 的 waiters） | 等待者（release、clear、bind、shutdown） | 加入既有的停止 | 停止收斂；停止已逾時或關閉未確認時立即回覆（第 5.2 節） | 停止的終態或期限 |
| `retired_drains` | 在途：退休 bridge 或保管紀錄的關閉 | `retire_opened_bridge`、保管取消 | `WorkerStopped`、`CustodyTerminal`（`closed:true` 移除；`closed:false` 轉失敗並永久保留，見 D1 iii） | IoWorker／帳本回條 |
| `bind_waits` | 等待者（bind） | bind 遇到在途工作 | `converge` 第 3 步的 `resume_bind_waits`、`fail_bind_waits`、`BindWaitTimeout` | 在途工作清空（每個事件出口都檢查）或期限 |
| `open_removal` | 開埠在途時收到拔除或清單判定消失（O2、O5） | `note_open_removal`、`device_attached`（在途開埠的路徑已不是目前路徑） | `converge` 第 1 步的 `finish_open_removal`、`begin_stop`、`apply_bind`、結算中的改指 | 在途開埠的終態 |
| `open_cancel_cause_pending`、`rebound_absorb_attach`、`attach_seen_during_open_stop` | issue 384 的事件先後記錄，不是在途工作 | 見程式註解 | 見程式註解 | 不需要推進 |
| `reattach_pending` | 在途：manager 再解析（`Effect::Reattach`） | `request_reattach` | `DeviceAttached`、`begin_external_attach` 受理或拒絕、停止；`converge` 在不是 `ATTACHING` 或已有 bridge 時清除 | manager 一定以 `DeviceAttached`、`BeginExternalAttach`、`AcceptCustody` 之一回應，或記在在途作業上、收尾後重起（第 4 節）；被拒時轉回欠重開（第 5.3 節） |
| `owed_reopen`（合併後） | **欠重開** | 見第 5.1 節 | `converge` 第 4 步執行或取消 | `converge` 每個事件都會檢查 |
| `login_run` | 在途：登入 | 開埠成功 | `LoginFinished` | 登入工作一定回報；逾時由 FSM 計時器處理 |
| `pending_not_found_retry` | issue 300 重試的身分 | NotFound 後的重試開埠 | 重試終態、停止、拔除 | 重試計時器；計時器到期才開埠 |

### 3.1 合併前與合併後

| 合併前 | 合併後 | 理由 |
|---|---|---|
| `reattach_after_settle`（O3：在途結算後再解析） | `owed_reopen = Some(OwedReopen::Reattach)` | 兩者都表示「在途工作清掉之後欠一次重開」，差別只在重開走哪條路 |
| `reopen_after_retired`（DR-8：退休回條後直接以目前路徑開） | `owed_reopen = Some(OwedReopen::Direct)` | 同上 |
| `finish_pending_open_stop` 的 Clear＋插回、`worker_stopped` 的拔除＋插回、W6 被拒 | 同一個 `owed_reopen` | 停止、clear、拔除不再各自決定何時重開 |
| `resume_after_removal`、`retired_drain_receipt`／`try_converge` 的重開分支 | `converge` | 單一的執行點 |
| `attach_failed_commit` 單筆（`Option`） | 佇列（`Vec`） | 同一 session 可以同時有兩筆開埠失敗在落盤；單筆會覆蓋前一筆的等待者（Q2） |
| `pending_attach` 同時算在途與等待者 | 只算等待者，必須掛在在途開埠上 | 等待者不得比它等的工作活得久（V053-decd40e-1） |
| manager `AttachOp::external_accepted` | 刪除，改為受理時歸零 `reattach_waiting` | 單調旗標會壓掉之後才到的再解析要求（V053-decd40e-4） |

`OwedReopen::Direct` 和 `OwedReopen::Reattach` 合用一個欄位，同一時間只會有其中一種。兩者並存時取 `Direct`：直接以目前路徑重開時，不必再交 manager 再解析。

## 4. manager（`SessionManager`）的在途標記

| 標記 | 種類 | 設定 | 清除 | 保證推進者 |
|---|---|---|---|---|
| `inflight[by_id]`（`AttachOp`） | 在途：attach 作業 | `spawn_attach_with` | `finish_worker_op`、`update_devices` 的未消費預開、`close_parked_for_bind`，三處都比對 `Arc` 身分 | attach worker 執行緒一定走到 `finish_worker_op_and_respawn` |
| `AttachOp::cancelled` | 作業已取消 | 改指、拔除、release、shutdown、bind | 不清除（作業結束即丟棄） | 作業的檢查點 |
| `AttachOp::device_gone` | 因裝置離線而取消 | `update_devices`、`detach_by_id(Removed)` | 不清除 | — |
| `AttachOp::respawn` | 離線取消後裝置已插回，收尾時要重起 | `respawn_after_gone_op` | 收尾時讀取 | `finish_worker_op` |
| `AttachOp::reattach_waiting` | 作業在途期間收到再解析要求（`Effect::Reattach`，或 manager clear 的再解析），還沒有被取用 | `spawn_attach_with(after_clear)`：在途去重分支，以及紀錄還在結算（`is_open_blocked`）的分支；manager 的 clear 在作業在途時直接設定 | `reattach_existing` 讀取 session 狀態時；外部 attach 被受理時；作業因改指或離線而取消時（Q6 優先於 Q5） | `finish_worker_op` |
| `AttachOp::parked`、`preopened` | 未消費的預開 handle | 佔位退休落盤失敗 | `spawn_attach_with`／bind 取走、`update_devices` 關閉、shutdown 關閉 | 下一次 attach、拔除或 shutdown |
| 帳本 `Opening` | 在途：開埠中，還沒有 handle | `register_*` | 開埠成功轉 `Taken`／`Held`、失敗以 NoHandle 結算；作業移除時只移除自己 token 的紀錄（Q7） | 登記者在下一個檢查點 |
| 帳本 `Taken`／`Held`／`Bridged`／`BridgeDraining`／`Closing` | handle 在某個持有者手上 | 見 `custody.rs` | 回條 | 持有者 |
| 帳本 `CloseFailed` | 關閉失敗，永久阻擋（D1 iii） | 關閉回條 `closed:false` | 不清除 | 需要人處理 |
| `settling`（名稱等待，BC-34 H1） | 等名稱集合穩定 | `update_devices` | 穩定、3 秒上限、裝置消失、手動 attach | 下一次 `update_devices` 或期限 |
| `recheck_names` | 偵測作業期間出現宣告名稱，作業結束後再判斷 | `update_devices` | `finish_worker_op` 之後 | 作業收尾 |
| `unconfirmed_closes` | by_id 有未確認關閉的 handle | 關閉回條 `closed:false` | 不清除（D1 iii） | 需要人處理 |
| `background_jobs` | 計數：開埠／落盤工作者已受理未執行完的工作、尚未結束的 attach worker 執行緒 | 送出工作、建立執行緒 | 工作送出最後一個事件之後 | 只供測試判定靜止，不影響行為 |

manager 的單一收尾點是 `finish_worker_op`。作業結束時是否要重起一個，只在這裡決定：

```
重起 = respawn 或 reattach_waiting
```

`reattach_waiting` 在三個地方歸零：`reattach_existing` 讀取 session 狀態時、外部 attach 被 actor 受理時、作業因改指或離線而取消時。歸零之後才到的再解析要求會重新設成 true，收尾時重起。

manager 的 clear（審查 F98 的再解析）：actor 回覆 `DETACHED` 時，除非 `last_error` 是 `DEVICE_REBOUND_REQUIRED`（issue 384，改指後不自動開新路徑），否則再解析一次；同一 by_id 有作業在途時，要求記在該作業的 `reattach_waiting` 上，不因去重而遺失。

## 5. 單一結算函式 `converge`

`SessionCore` 的事件分派在處理完每一個 mailbox 項目後，都會呼叫 `converge(now)`（唯一的呼叫點）。停止、clear、改指、拔除、開埠終態、落盤回條、排空回條、保管終態都不另外寫重開或喚醒，只更新各自的標記，下一步由 `converge` 決定。

```
converge(now):
  1. 拔除標記：open_removal 存在、沒有開埠在途 → finish_open_removal
     （收斂為 DETACHED＋DEVICE_REMOVED／DEVICE_NOT_FOUND；期間已插回且裝置在 → 欠重開 Reattach）（O2、O3、O5）
  2. 清除已滿足的標記：已有 bridge 且沒有停止 → 欠重開、reattach_pending 清除；
     RELEASED → 欠重開清除；不是 ATTACHING → reattach_pending 清除（Q4）
  3. bind 等待者：bind_waits 不空 → resume_bind_waits（阻擋的在途工作都清空才重新走 bind，否則不動）（Q1、Q2）
  4. 欠重開：
     Reattach → resume_after_removal：
       取消：開埠在途、reattach_pending、已有 bridge、停止中、shutdown、裝置不在、不是 ATTACHING／DETACHED
       等待：retired_drains 不空、bind_waits 不空、未確認關閉、交接凍結
       執行：清 last_error、request_reattach（ATTACHING、reattach_pending、Effect::Reattach）
     Direct → resume_direct：
       等待：retired_drains 不空、保管紀錄、開埠在途、保管開埠；bind_waits 不空、交接凍結
       取消：不是 ATTACHING、停止中、已有 bridge、shutdown、裝置不在
       執行：以 known_real_path 開埠（open_real_path）
```

等待者不在 `converge` 回覆：每個等待者都由它所掛的在途工作結算時回覆（`begin_stop`、`bridge_opened`、`state_committed`、停止的期限與關閉未確認），見第 5.2 節。

### 5.1 設定與取消欠重開的地方（全部）

| 事件 | 條件 | 種類 |
|---|---|---|
| 開埠在途時拔除再插回（O3） | `finish_open_removal` 時 `replugged` 且裝置在 | Reattach |
| 開埠在途的停止期間拔除再插回 | `finish_pending_open_stop`，kind 為 Removed 或 Clear，期間收到插回 | Reattach |
| **一般 `READY`／`ATTACHED` 的拔除排空期間插回（BC-45）** | 排空期間的 `DeviceAttached` 記為已插回；`worker_stopped` 的 Removed 回條（`handle_closed:true`）時裝置在 | Reattach |
| clear／`recover --force` 收尾後 manager 的再解析被拒（W6 `BeginExternalAttach` 因在途工作被拒） | 狀態 `DETACHED`，或 `ATTACHING` 且 `reattach_pending`；先清 `reattach_pending` | Reattach |
| `device_attached`、`reprobe_tick`、`recover` 撞上 `retired_drains`（DR-8 單次在途） | 沒有 bridge、`retired_drains` 不空 | Direct |
| `session.attach` 撞上在途工作（只因 `retired_drains` 不空也算） | 進入 `attach_inflight` 分支、沒有未確認關閉 | Direct |
| `recover`（REATTACH）撞上開埠在途或 W6 等 offer | 在途工作沒有留下 bridge 時由它接回；留下 bridge 時第 2 步取消 | Direct |
| recover 撞上已發 `ClaimForStop` 的保管紀錄 | `external_claimed` | Direct |
| 改指（`DeviceDetached(Rebound)`）落在被取消開埠的結算中 | DETACHED、沒有可移除的開埠在途、`open_removal` 或 `retired_drains` 還在 | **取消**全部欠重開，寫 `DEVICE_REBOUND_REQUIRED` 並吸收同一次改指的 `DeviceAttached`（Q6 優先於 Q5，Python `_detach_by_id`） |
| 拔除（`DeviceDetached`） | — | 取消 `Direct` |
| bind 接手在途開埠（`pending_open_stop(Bind)`）期間拔除又插回 | `finish_pending_open_stop`，`post_kind` 為 Removed、期間收到插回、裝置在 | Reattach（隨即由 `apply_bind` 記為 `PendingBindCommit::replugged` 並清除） |
| 改綁（`apply_bind`） | — | **取消** `Reattach`（拔除標記屬於舊綁定）；取消前記下同一 by_id 是否曾插回 |

另外一處不經欠重開、直接要求 manager 再解析：bind 的等待者都已回覆之後才完成的改綁（manager 的 bind 執行緒已結束，不會再送 `DeviceOnline`；Python `_complete_drain` 的 bind 分支同樣自行 `_spawn_attach(target)`）。改綁的落盤失敗：bind 回例外、session 停在 `DETACHED`，由使用者的下一次操作或熱插接回（0.5.2 與 Python 相同；OD-63 parked 的既有契約以這個狀態為前置，`custody.rs` 的 DR-2(b)、DR-7）；只有 bind 等待期間同一 by_id 曾拔除又插回（`apply_bind` 清除拔除標記與欠重開之前記在 `PendingBindCommit::replugged`）時才交 manager 再解析，因為這次插回不會再通知（Q5）。

### 5.2 等待者的回覆

`pending_attach` 只是等待者。它等的開埠結算時，依結算的種類回覆：

| 結算 | 回覆 |
|---|---|
| 開埠成功、落盤成功 | 原本的成功回覆 |
| 開埠失敗 | 原本的失敗回覆（ATTACH_FAILED、DEVICE_STILL_HELD 等） |
| 停止接管了這次開埠（release、shutdown、clear、`recover --force`、拔除、改指、bind） | `begin_stop` 建立 `pending_open_stop` 時立即回覆 `SESSION_RECOVERING`，不限停止種類（與落盤中的 attach、Python `attach_device:3581-3631` 相同） |

停止的等待者：

| 情況 | 回覆 |
|---|---|
| 停止收斂 | 各自原本的回覆 |
| 加入時停止已逾時（`drain_stalled`） | release 立即回 `DRAIN_STALLED`；clear、bind 立即回 `SESSION_RECOVERING`＋`drain_stalled`（Python `clear_session`／`bind_session` 遇待決 drain 相同） |
| 關閉未確認（D1 iii，停止不會完成） | clear、bind 的停止：等待者立即回 `SESSION_RECOVERING`＋`drain_stalled`；release 的停止：自身 bridge 立即回 `DRAIN_STALLED`，開埠在途或退休 bridge 照 T-1 等首次期限；shutdown 自己的停止與拔除、改指的停止（等待者只會是加入的 shutdown）：照 0.5.2 不回覆 |
| shutdown 加入既有停止 | 一律排進該停止、隨它收尾（`ControlEvent::Shutdown` 是 daemon 停止序的內部事件，不是用戶端 RPC）。關閉未確認時不回覆，manager 停止序以期限判為未排空（`shutdown_phase2` 只把 `ok:true` 算排空；`drain_release.rs` 的 DR-4(b)）；併入 release 停止者隨 release 回 `DRAIN_STALLED`（與 0.5.2 相同） |
| 改指的停止待決時收到 clear | 不併入改指，回 `SESSION_RECOVERING`（改指的結果不得被 clear 改寫，Q6） |

### 5.3 manager 再解析的回應

`request_reattach` 送出 `Effect::Reattach` 之後，manager 有三種回應：

1. `DeviceAttached`：actor 開埠。
2. `BeginExternalAttach`（fallback session 的 W6 再偵測）：受理時記下 token，等 offer；**拒絕時**，如果狀態是 `DETACHED`，或者是 `ATTACHING` 而且 `reattach_pending`，就清掉 `reattach_pending`、設欠重開 `Reattach`。在途工作（例如退休的 bridge）結算後，由 `converge` 再要求一次。
3. `AcceptCustody`：actor 以 `ClaimCustody` 開埠。

同一 by_id 有作業在途（或作業的紀錄還在結算）時，要求記在該作業的 `reattach_waiting` 上，收尾後重起，屆時再以上述三種之一回應。

manager 端：`reattach_existing` 的開埠失敗之後，只有在作業仍然有效（`still_valid`）時才補送 `DeviceAttached`。作業如果已經因改指、拔除、release 或 shutdown 取消，就不補送：改指依 BC-40 不自動開新路徑；拔除後的插回由 `respawn` 在 `finish_worker_op` 接回。

### 5.4 Q7：移除前比對 token

帳本 `Opening` 紀錄與作業表項目一律比對身分之後才移除：

- `finish_worker_op`：比對 `Arc` 身分（issue 420 已修，見 8ce77096）。
- `update_devices` 的未消費預開、`close_parked_for_bind`：作業表項目比對 `Arc` 身分；`Opening` 只移除 token 屬於該作業的紀錄（`AttachOp::owns_record`）。

## 6. 已知缺陷對照

| 編號 | 違反 | 根因（以本設計的語言描述） | 修法 |
|---|---|---|---|
| V053-decd40e-1 | Q1、Q2、Q4、Q5 | `pending_attach` 被 clear／shutdown 接管後沒有回覆，又被當成開埠在途，擋住之後所有開埠 | 5.2：`begin_stop` 不限種類回覆並取走 |
| V053-decd40e-2 | Q1 | clear 收尾後的再解析被 W6 拒絕時狀態已是 `ATTACHING`，沒有記下欠重開 | 5.3：拒絕時轉回欠重開 |
| V053-decd40e-3 | Q6 | `reattach_existing` 開埠失敗後不檢查作業是否有效就補送 `DeviceAttached` | 5.3 manager 端 |
| V053-decd40e-4 | Q1 | `external_accepted` 單調為真，壓掉之後才到的 `reattach_waiting` | 第 4 節：刪除 `external_accepted`，受理時歸零 `reattach_waiting` |
| A（BC-45） | Q5 | 一般拔除排空期間插回，`DeviceAttached` 在 `RECOVERING` 被忽略 | 5.1：排空期間記下插回，回條時設欠重開 |
| B | Q1 | `session.attach` 撞上 `retired_drains` 只改狀態為 `ATTACHING`，沒有欠重開 | 5.1：設 `Direct` |
| C | Q7 | `update_devices` 的未消費預開與 `close_parked_for_bind` 不比對 token 就移除 `Opening` | 5.4。兩支窮舉都到不了（見 7.3），以程式審閱與 token 比對修正 |

窮舉另外找到的類別、各類的最短順序與對應的修正，見 7.1、7.2 的表。

## 7. 驗證：有界窮舉

驗收以窮舉為準（rulings v053「收斂規則」最後一段）。actor 層在 `crates/sw-core/tests/v053_convergence.rs`，manager 層在 `crates/sw-core/tests/v053_single_handle.rs`。範圍、模型的結果限制與沒有涵蓋的部分，詳見兩支測試的說明。數字都是除錯建置、本機單一測試行程。

### 7.1 actor 層：`v053_convergence_actor_exhaustive`

- **測試台**：`CoreHarness`。測試代替 manager 與 executor，所有非同步回應都是待送達項目，由窮舉決定先後：開埠（`OpenBridge`、`ClaimCustody`）、排空回條（`BeginDrain`）、落盤（`Persist`）、manager 的 attach 作業（`Reattach`、fallback session 的插回、bind 後的 `DeviceOnline`）、W6 外部 attach 的 worker、保管紀錄的關閉、登入。
- **動作**：
  - 送達任一待送達項目，並枚舉結果：開埠 Ok／Cancelled／NotFound／其他失敗／CloseBlocked（只在 manager 會回它時）；回條 closed:true／false；落盤成功／失敗；W6 offer／開埠失敗；保管關閉 closed:true／false；登入只有成功。
  - 外部事件：拔除、只有清單判定消失、插回同路徑、插回新路徑、改指、clear、recover、`recover --force`、`session.attach`、`device.attach`、release、shutdown、bind。
  - 計時器推進 4 秒（超過停止期限 3 秒、issue 300 重試 1 秒）。
- **起點**（23 個）：`READY`、`ATTACHED`、`DETACHED`（在線與離線）、`RELEASED`，各來源的開埠在途（熱插、`session.attach`、`device.attach`、落盤中的 `device.attach`、recover、黏著重開、issue 300 重試、出生即接管、W6 外部保管），fallback session 的變體，以及以前置順序推到的中間時點（一般拔除的排空在途、clear 收尾後等再解析、開埠成功後依 O2 退休而舊 handle 仍在關閉、落盤失敗之後、release 等退休回條且首次期限已過）。
- **搜尋**：依深度 BFS。每個節點從起點重播，以「actor 在途標記快照＋測試台待送達項目＋檢查器簿記」去重。BFS 給出的就是最短順序。每條順序最多 3 個外部事件、總長最多 3 步（不含前置順序）。
- **檢查**：Q3 與重複回覆每一步都檢查。Q1、Q2、Q4、Q5、Q6 在靜止時檢查：待送達項目清空、計時器推進到不再產生新工作。到深度上限的節點，以預設結果推進到靜止之後再檢查。被拒絕的 clear、attach、release（回 `SESSION_RECOVERING`）不改變 Q5／Q6 的簿記。
- **違反類別**：Q 編號＋終態簽章。每個起點、每類只保留第一條（最短）順序。

**未修的程式**（`348feab2` 的 `src/`，與本輪起點 `d973615c` 相同，只加上 manager 背景工作計數；測試檔為本版）：23 個起點、42,371 個節點（各深度 23／346／3,966／38,036）、38.4 秒；21 類、159 條（起點×類別）。下表每類列出步數最少的一條（起點寫成「來源、是否 fallback、前置順序」），「解決」欄是對應的設計段落（類別與修正不是一對一追蹤，同一個修正常解掉多類）：

| 數量 | 類別 | 最短順序（起點 → 順序） | 解決 |
|---|---|---|---|
| 13 | Q1 停在 `ATTACHING` | （W6 外部保管，fallback）→ recover、W6 開埠失敗 | 5.1 recover×W6 設 `Direct`；decd40e-2 |
| 18 | Q1 停在 `RECOVERING` | （`RELEASED`）→ `device.attach`、bind、clear；其中 15 條是 bind 等待逾時（SPEC-GAP 1） | 5.2 停止等待者；5.1 orphaned bind 再解析 |
| 2 | Q1 停機沒有完成 | （`device.attach` 在途）→ 開埠其他失敗、拔插、shutdown | 5.2；5 `converge` |
| 4 | Q1 預設推進不收斂 | （`RELEASED`）→ `device.attach`、開埠其他失敗、拔插 | 5 `converge`（欠重開合併） |
| 2 | Q2 attach 回覆 0 次 | （`device.attach` 在途）→ shutdown、開埠 Cancelled | decd40e-1 |
| 7 | Q2 bind 回覆 0 次 | （熱插在途，fallback）→ 開埠成功、bind、回條 closed:false | 5.2 關閉未確認 |
| 15 | Q2 clear 回覆 0 次 | （`READY`，fallback）→ clear、回條 closed:false | 5.2 關閉未確認 |
| 10 | Q2 device_attach 回覆 0 次 | （熱插在途，fallback）→ 開埠 NotFound、`device.attach`、clear | decd40e-1 |
| 9 | Q2 session_attach 回覆 0 次 | （熱插在途，fallback）→ 開埠 NotFound、`session.attach`、clear | 3 `attach_failed_commit` 佇列；decd40e-1 |
| 2 | Q2 shutdown 回覆 0 次（不含關閉未確認） | （`device.attach` 在途）→ clear、開埠 NotFound、shutdown | decd40e-1 |
| 16 | Q3 同時兩個 handle | （`READY`）→ clear、回條 closed:true、recover | 5.3 manager 再解析去重；5 `converge` |
| 4 | Q4 殘留 `open_in_flight`＋`pending_attach` | （`RELEASED`）→ `device.attach`、拔除、clear | decd40e-1 |
| 4 | Q4 殘留 …＋`open_removal` | （`RELEASED`）→ `device.attach`、clear、插回新路徑 | decd40e-1；5 第 (1) 步 |
| 2 | Q4 殘留 …＋`pending_open_stop` | （`device.attach` 在途）→ clear、開埠 NotFound、clear | decd40e-1；5.2 |
| 10 | Q4 殘留 …＋`reattach_pending` | （熱插在途，fallback）→ 開埠 NotFound、`session.attach`、clear | decd40e-1 |
| 4 | Q4 殘留 …＋`reattach_pending`＋`open_removal` | （`RELEASED`）→ `device.attach`、插回新路徑、clear | decd40e-1；5.1 |
| 2 | Q4 殘留 `pending_open_stop` | （`device.attach` 在途）→ clear、開埠 NotFound、改指 | 5.2；5.1 結算中改指 |
| 11 | Q4 殘留 `reattach_pending` | （`READY`，fallback）→ clear、回條 closed:true、recover | 5 第 (2) 步；decd40e-2 |
| 21 | Q5 插著卻不接 | （`READY`）→ 拔插、回條 closed:true（**BC-45**） | 5.1 排空期間記下插回 |
| 2 | Q5 重開不只一次 | （`device.attach` 在途）→ 開埠其他失敗、clear、拔插 | 5.1 `owe_reopen`（`Direct` 優先、只記一次） |
| 1 | Q6 改指後自動開新路徑 | （出生即接管）→ 改指、拔插、改指 | 5.1 改指取消欠重開 |

已知缺陷各自的順序（都在上表的類別內）：decd40e-1 為（`device.attach` 在途）→ 拔除、clear、開埠成功（Q4 殘留 `pending_attach`），以及 → shutdown、開埠 Cancelled（Q2 attach 沒有回覆）；decd40e-2 為（fallback 的 `session.attach`，開埠成功後依 O2 退休、舊 handle 仍在關閉）→ 改指、clear、manager 再解析（Q1 停在 `ATTACHING`）；A（BC-45）為（`READY` 拔除排空中）→ 插回同路徑、回條 closed:true（Q5）；B 為（落盤失敗之後）→ `session.attach`、回條 closed:true（Q1 停在 `ATTACHING`）；decd40e-3、decd40e-4 屬 manager 層（7.2）。

**修正後**：23 個起點、42,975 個節點（各深度 23／346／3,995／38,611）、37.1 秒；2 類、19 條，全部是 bind 等在途工作逾時（順序都含 bind 與計時器到期）：Q1 停在 `RECOVERING` 15 條（最短：熱插在途，fallback → recover、bind、計時器），Q5 插著卻不接 4 條（最短：W6 外部保管 → bind、拔插、計時器）。這一族待第 8 節 SPEC-GAP 1 裁決，測試照實保持紅燈。

### 7.2 manager 層：`v053_convergence_manager_exhaustive`

- **測試台**：`ManagerRig`，真的 `SessionManager`，加上可暫停開埠的假裝置與既有的暫停點：`block_open`（登記後開啟中）、pre-take hook（登記前）、`external_attach_pre_register_hook`、`finish_attach_op_pre_lock_hook`（作業收尾）。
- **乘積**：來源（熱插、`device.attach`、issue 300 重試、出生即接管、黏著重開、W6 外部 attach）× 停住的位置 × 停住期間 1～2 個事件（拔除、插回同路徑、插回新路徑、改指、clear、release；相鄰不重複、新路徑最多一次、release 只在最後）× 放行後開埠的結果（成功；停在開啟中者另有 NotFound）× W6 作業收尾停住時是否再送 clear。共 551 格。
- **靜止**：背景工作計數歸零、作業表為空、帳本沒有紀錄、狀態不是 `ATTACHING`／`RECOVERING`，actor 屏障（`GetState`）之後再確認一次。輪詢加期限只當安全網，期限到記為違反，不作通過判定。
- **檢查**：Q1、Q2（RPC 沒有回覆）、Q3（時序中同時開啟的 handle 數）、Q4（殘留作業、帳本紀錄、背景工作）、Q5（消失又出現或 clear 受理後裝置在線卻 0 handle）、Q6（改指後沒有新的使用者操作卻開了新路徑）。被拒絕的 clear 不改變 Q5／Q6 的判定。

**未修的程式**（同 7.1 的基準）：551 格、216.0 秒（違反的格子要等到安全網期限才結束），4 類、77 格：

| 類別 | 最短格子 | 解決 |
|---|---|---|
| Q1 停在 `ATTACHING` | `device.attach` × 開啟中停住 × [clear] × 成功 | decd40e-1 |
| Q2 device_attach 沒有回覆 | 同上 | decd40e-1 |
| Q5 插著卻不接 | `device.attach` × 開啟中停住 × [clear] × NotFound | decd40e-1；SPEC-GAP 4 |
| Q6 改指後自動開新路徑 | W6 外部 attach × 開啟中停住 × [改指] × NotFound | decd40e-3 |

decd40e-4 的格子（W6 外部 attach × 開啟中停住 × [改指] × 成功 × 收尾停住時再送 clear）在 Q1 類內。

**修正後**：551 格、19.5 秒，0 個違反。

### 7.3 沒有涵蓋的部分

- actor 層：登入失敗、reboot recovery、self-test、console、互動 lease、FLASHING；改綁到另一塊板（BC-34，由 `i420_*` 涵蓋）；OD-63 佔位 attach、交接凍結、`ClaimByIdForRelease` 的非空認領；持有 bridge 時的 recover（會先走 TX 作業，測試台不執行命令作業）。
- manager 層：關閉失敗、落盤失敗、bind、OD-63 parked 作業、recover、`session.attach`（actor 層涵蓋）、shutdown（由 `v053_single_handle_replug_yields_to_stop` 涵蓋）。熱插等來源的作業收尾停住格子不產生：它們的 attach worker 只送通知、在開埠停住點之前就已收尾。
- 已知項目 C（Q7）兩層都到不了：未消費預開需要佔位退休落盤失敗，`close_parked_for_bind` 需要 bind 遇到 parked 作業，兩者都不在 manager 層的乘積內。
- 計時器只推進固定的 4 秒；登入等待、bind 等待（3 秒）在這個步長內都會到期。

### 7.4 數字與深度

| 測試 | 深度 | 程式 | 規模 | 時間 | 結果 |
|---|---|---|---|---|---|
| actor | 3（預設） | 未修 | 42,371 節點 | 38.4 秒 | 21 類、159 條 |
| actor | 3（預設） | 修正後 | 42,975 節點 | 37.1 秒 | 2 類、19 條（SPEC-GAP 1） |
| actor | 4（`SW_V053_CONV_DEPTH=4`） | 修正 (a)(b) 之前（當時 22 個起點） | 206,801 節點 | 232 秒 | 4 類、39 條 |
| actor | 4 | 修正 (e) 之前 | 210,926 節點 | 250.7 秒 | 3 類、36 條（含 (e) 7 條） |
| actor | 4 | 修正後 | 210,898 節點（第 4 層 167,923） | 235.1 秒 | 3 類、29 條（SPEC-GAP 1） |
| manager | 2（預設） | 未修 | 551 格 | 216.0 秒 | 4 類、77 格 |
| manager | 2（預設） | 修正後 | 551 格 | 19.5 秒 | 0 |
| manager | 3（`SW_V053_MGR_DEPTH=3`） | 修正 (d) 之前 | 1,919 格 | 77.6 秒 | 1 類、2 格 |
| manager | 3 | 修正 (d) 之後 | 1,919 格 | 70.3 秒 | 0 |

未修的 actor 數字是以最終的測試檔在 `348feab2` 的 `src/`（加上背景工作計數）上量的。manager 深度 3 是在最後兩項產品調整（shutdown 在關閉未確認時不回覆、改綁落盤失敗的再解析條件，見 (a)(e)）之前量的；這兩項只影響 shutdown 與 bind，都不在 manager 層的乘積內（7.3）。

**深度怎麼定**：兩支的預設深度（actor 3 步、manager 停住期間 2 個事件）合計約 57 秒，符合 90 秒的預算；各加一層合計約 310 秒，所以加一層的版本由環境變數開啟、手動執行。加一層找到的新類別都已處理：

- (a) actor 深度 4：已逾時的 release 停止上加入的 shutdown，關閉未確認之後永遠沒有回覆。一度改為立即回 `DRAIN_STALLED`，但與既有契約 DR-4(b)（關閉回條失敗時不回覆 shutdown）衝突，已退回；shutdown 是 daemon 停止序的內部事件，關閉未確認時照 0.5.2 不回覆，檢查器對它的 Q2 改為「最多一次、不得 `ok:true`」（SPEC-GAP 2）。
- (b) actor 深度 4：clear、release、clear、開埠 Cancelled。這是模型假象：被拒絕的 release 在模型裡仍取消了開埠。修正模型：release 只在沒有停止待決時取消開埠（對應 `release_request_with_ack` 與 `route_after_release_settle`）。
- (c) actor 深度 4：`RELEASED` 上 `device.attach` 在途時 bind、改指、計時器（Q6）。追蹤確認是 bind 等待逾時之後的結果，屬 SPEC-GAP 1 同一族，暫不另修。
- (d) manager 深度 3：W6 外部 attach × 開啟中停住 × [插回同路徑、改指、clear]（Q1 停在 `ATTACHING`）。clear 收尾的再解析撞上還在收尾的作業時沒有記下，修正：5.3，`is_open_blocked` 分支與在途去重一樣記 `reattach_waiting`。
- (e) actor 深度 4：（各來源的開埠在途）→ bind、拔插、開埠成功、改綁落盤失敗（Q5，7 條）。改綁落盤失敗一律再解析會破壞 OD-63 parked 的既有契約（SPEC-GAP 5），改為只在 bind 等待期間同一 by_id 曾拔除又插回時再解析（5.1）；issue 300 重試起點的那一條走 bind 接手在途開埠的路徑，插回記在 `attach_seen_during_open_stop`，同樣在結算時轉成欠重開交給 `apply_bind`。

修正後再加一層：manager 深度 3 為 0；actor 深度 4 只剩 SPEC-GAP 1 那一族（29 條全部含 bind 與計時器到期）。actor 深度 5 沒有跑（依節點成長估計超過 20 分鐘）。

## 8. 規則允許的停留與待裁決（SPEC-GAP）

1. **bind 等在途工作逾時**：bind 遇到在途工作（退休回條、開埠、落盤中的 attach）而等待逾時時，actor 回 `SESSION_RECOVERING`＋`drain_stalled`、停在 `RECOVERING`；在途工作之後結算也不離開。這違反 Q1 原文（計時器到期後仍須離開），裝置在線時另違反 Q5。Python 同樣停住；`drain_release.rs` 的 `wp510r_r3_p8_7bb9935_accept_custody_rejected_when_state_would_not_open` 以這個 `RECOVERING` 為前置斷言，任何讓它離開的修法都會改變該斷言。可選：在途工作結算時離開（改該斷言）、維持 Python（Q1 加例外）、或另設計時器。actor 窮舉照實保持紅燈。同族的另一個結果在加深一層時出現：`RELEASED` 上 `device.attach` 在途時 bind、改指，bind 等待逾時後在途開埠結算，session 離開 `RECOVERING` 並以改指後的新路徑接回（Q6）；這條路徑的結果取決於本項的裁決，暫不另修。
2. **關閉未確認（D1 iii）**：關閉回條 `closed:false` 時 session 可以停在 `RECOVERING`、停止待決與欠重開可以保留、shutdown 可以不結束 actor；等待中的 RPC 仍恰好回覆一次。shutdown 的等待者例外：`ControlEvent::Shutdown` 是 daemon 停止序的內部事件、不是用戶端 RPC，既有契約 `drain_release.rs` 的 `wp510r_r3_dr4_shutdown_retired_close_failure_reports_not_drained`（DR-4(b)）規定關閉回條失敗時不回覆，manager 的 `shutdown_phase2` 以期限判為未排空（只有 `ok:true` 算排空）；此時 actor 也不會結束，提早回覆不會讓停止序更快。窮舉只對 `close_unconfirmed` 豁免 Q1、Q4、Q5，以及 shutdown 等待者的 Q2 改為「最多一次、且不得回 `ok:true`」。本輪一度讓 shutdown 在關閉未確認時立即回 `DRAIN_STALLED`，與 DR-4(b) 衝突，已退回 0.5.2 的行為。
3. 5.2 的「停止已逾時或關閉未確認時 release、clear、bind 的等待者立即回覆」與「改指的停止待決時 clear 不併入」為新的回覆時機（Python 對應 `clear_session`／`bind_session` 遇待決 drain）。
4. clear 時在途開埠以 NotFound／其他失敗結束，視為 clear 之後的那一次開埠（不再另開）。
5. 第 5.1 節末的直接再解析（bind 的等待者已由期限回覆之後才完成的改綁；bind 等待期間曾插回而改綁落盤失敗）。沒有插回的改綁落盤失敗不再解析、session 停在 `DETACHED`（0.5.2 與 Python 相同）：本輪一度改為落盤失敗一律再解析，會讓 manager 立刻認領 OD-63 parked 的 handle，與 `custody.rs` 的 `gpx_bound_parked_unplug_close_replug_not_overwritten`、`test_dr2_b_release_bound_session_waits_parked_unplug_close`、`test_parked_continuation_spawn_attach_claims_same_token_and_settles_on_open_close` 的前置（parked 未被取走）衝突，已退回。窮舉的模型因此補上 manager `clear()` 的 F98 再解析（clear 回 `DETACHED` 時 `spawn_attach_with`），否則「bind 落盤失敗之後 clear」會被誤判為 Q5。
6. manager 的 clear 在 `DEVICE_REBOUND_REQUIRED` 時不再解析；被取消開埠的結算中改指寫 `DEVICE_REBOUND_REQUIRED`（Python `_detach_by_id` 對沒有 bridge 的 session 寫原因）。
7. BC-34 H9：板子改歸宣告的 target 後，原動態 session 依 O4 寫 `DEVICE_REMOVED`（編排者核准改寫三支 `i420_h9_*` 的預期）。
