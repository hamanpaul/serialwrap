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
| `bind_stall` | bind 等在途工作逾時之後的 `RECOVERING`（期限已回覆 bind，在途工作可能還沒結算） | `bind_wait_timeout` | `converge` 第 4 步（session 已被其他操作帶離 `RECOVERING`、停止或 shutdown 接手）、寬限到期 | 在途工作清空後由 `converge` 排寬限計時器 `BindStallSettle`；到期一定離開（第 5.5 節） |
| `released_hold` | 釋出仍有效的記號：目前的 `RECOVERING` 是由 `RELEASED` 直接轉入，不是在途工作 | `set_state_with`（`RELEASED` → `RECOVERING`） | `set_state_with`（轉入其他任何狀態） | 不需要推進；離開 `RECOVERING` 由 `bind_stall`、recover 或 clear 負責 |
| `open_removal` | 開埠在途時收到拔除或清單判定消失（O2、O5） | `note_open_removal`、`device_attached`（在途開埠的路徑已不是目前路徑） | `converge` 第 1 步的 `finish_open_removal`、`begin_stop`、`apply_bind`、結算中的改指 | 在途開埠的終態 |
| `open_cancel_cause_pending`、`rebound_absorb_attach`、`attach_seen_during_open_stop` | issue 384 的事件先後記錄，不是在途工作 | 見程式註解 | 見程式註解 | 不需要推進 |
| `attach_absorbed_by_open` | 一般開埠在途時收到的同路徑 `DeviceAttached`，由那次開埠代表 | `device_attached` | 該次開埠的 `BridgeOpened`；結果是 `CloseBlocked` 而沒有停止接管時轉成欠重開（第 5.1 節） | 開埠工作一定回報 `BridgeOpened` |
| `reattach_pending` | 在途：manager 再解析（`Effect::Reattach`） | `request_reattach` | `DeviceAttached`、`begin_external_attach` 受理或拒絕、停止；`converge` 在不是 `ATTACHING` 或已有 bridge 時清除 | manager 一定以 `DeviceAttached`、`BeginExternalAttach`、`AcceptCustody` 之一回應，或記在在途作業上、收尾後重起（第 4 節）；被拒時轉回欠重開（第 5.3 節） |
| `owed_reopen`（合併後） | **欠重開** | 見第 5.1 節 | `converge` 第 5 步執行或取消 | `converge` 每個事件都會檢查 |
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

作業移出在途表時，等在它上面的 release（`release_watch`）在同一個臨界區結算，之後才通知等待者。這一條適用於每個移出作業的地方：`finish_worker_op`、`update_devices` 的未消費預開、`close_parked_for_bind`。少了它，release 只能等到期限回 `DRAIN_STALLED`，session 停在 `RECOVERING`。`close_parked_for_bind` 另外要帶回「重起」的要求（同一條件，`AttachOp::wants_respawn`），由 `bind` 在改綁有結果之後補排。

作業一旦被取消，就不再代為通知 session（`reattach_existing` 開頭檢查）：改指依 Q6 不自動開新路徑；拔除後的插回與之後的再解析要求由收尾重起的作業處理。

**佔位退休的交接（OD-63）**：`RELEASED` 佔位的 `device.attach` 開埠成功後退休佔位、落盤，再放行交接作業；handle 這段期間在帳本（`Held{Worker}`，紀錄 token 等於作業 token）。

- 落盤期間這塊板改綁給既有 session：作業以外部 attach 協定（`BeginExternalAttach` → `Held{Session}` → `CustodyOffer`）把同一個 handle 交給它，與 `rebind_detached` 共用 `offer_worker_custody`。
- 沒有人認領（作業已取消、session 未受理）：`close_unclaimed_handoff` 關閉 handle，`finish_worker_op` 等到終態才移出作業並結算 release 的等待；裝置仍在原路徑時重起一次作業。
- 落盤失敗：這塊板已改綁，或有人等這個作業（release、插回、再解析）時，照樣放行作業走上面的流程；都沒有才存回未消費預開（parked）。

**改指與目前路徑的開埠**：`update_devices` 先寫裝置表、再關閉未消費的預開 handle，最後才送改指的通知，中間可能隔很久。期間 clear 或 attach 已經以目前路徑登記開埠時（`Inner::opening_at`：帳本紀錄的路徑等於目前路徑、沒有被取消），這次改指說的是舊路徑，不取消它，也不重複通知。

由這次更新自己關閉的預開 handle 也不送改指：它的帳本紀錄還在時，session 不會有舊路徑的 handle 或開埠在途，沒有東西要停止；關閉後以新路徑通知一次即可。若仍送改指，會取消剛發出、還在等關閉的開埠再開一次，不符合 Q5 的「恰好一次」。

**改綁落盤失敗之後的手動 attach**：改綁落盤失敗之後 actor 不知道裝置在線。`session.attach`、`session.recover` 送進 actor 之前，`before_manual_attach` 以 manager 的裝置表為準，裝置在線就先告知 actor（`DevicePresent`），請求才會受理：有未消費預開時接手 parked handle，沒有時以目前路徑開一次；裝置不在線、或仍受 RELEASED 保護（含紀錄屬於別的 session）時照舊拒絕，後者要用 `device.attach` 解除。改綁的目標是在線裝置的另一個路徑（別名）時，裝置表還是舊名稱，先改用綁定的名稱（`name_device_as_bound`；改綁成功時由 `rename_for_bound_alias` 處理）。沒有手動操作時照舊停在 `DETACHED`，不自動接回（第 8 節第 5 項）。

manager 的 clear（審查 F98 的再解析）：actor 回覆 `DETACHED` 時，除非 `last_error` 是 `DEVICE_REBOUND_REQUIRED`（issue 384，改指後不自動開新路徑），否則再解析一次；同一 by_id 有作業在途時，要求記在該作業的 `reattach_waiting` 上，不因去重而遺失。

## 5. 單一結算函式 `converge`

`SessionCore` 的事件分派在處理完每一個 mailbox 項目後，都會呼叫 `converge(now)`（唯一的呼叫點）。停止、clear、改指、拔除、開埠終態、落盤回條、排空回條、保管終態都不另外寫重開或喚醒，只更新各自的標記，下一步由 `converge` 決定。

```
converge(now):
  1. 拔除標記：open_removal 存在、沒有開埠在途 → finish_open_removal
     （收斂為 DETACHED＋DEVICE_REMOVED／DEVICE_NOT_FOUND；期間已插回且裝置在 → 欠重開 Reattach）（O2、O3、O5）
  2. 清除已滿足的標記：已有 bridge 且沒有停止 → 欠重開、reattach_pending 清除；
     不是 ATTACHING → reattach_pending 清除（Q4）
     （RELEASED 不另外處理：release 的停止開始時已清除欠重開，RELEASED 期間沒有地方會再設）
  3. bind 等待者：bind_waits 不空 → resume_bind_waits（阻擋的在途工作都清空才重新走 bind，否則不動）（Q1、Q2）
  4. bind 逾時後的 RECOVERING：bind_stall 存在 → settle_bind_stall
     （已離開 RECOVERING、停止或 shutdown 接手 → 清除；在途工作都清空 → 排一次寬限計時器）（Q1）
  5. 欠重開：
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
| 改指取消了 manager 在途的 attach 作業（`DeviceDetached(ReboundInterrupted)`） | DETACHED、沒有可移除的開埠在途；不論作業是否已經收尾 | 同上。manager 在寫入裝置表的同一臨界區判定，結果不隨 actor 處理得快慢而不同 |
| 拔除（`DeviceDetached`） | — | 取消 `Direct` |
| bind 接手在途開埠（`pending_open_stop(Bind)`）期間拔除又插回 | `finish_pending_open_stop`，`post_kind` 為 Removed、期間收到插回、裝置在 | Reattach（隨即由 `apply_bind` 記為 `PendingBindCommit::replugged` 並清除） |
| 開埠在途時吸收了同路徑的 `DeviceAttached`，而該次開埠因 by_id 被別人持有（佔位退休的交接 handle）而沒有開（`CloseBlocked`） | 沒有停止接管、沒有未確認關閉、裝置表仍是同一路徑 | Reattach |
| 改綁（`apply_bind`） | — | **取消** `Reattach`（拔除標記屬於舊綁定）；取消前記下同一 by_id 是否曾插回 |
| bind 等在途工作逾時，寬限到期 | 裝置在線、原本不是 `RELEASED`、最後的裝置事件不是改指 | Reattach（第 5.5 節） |

另外一處不經欠重開、直接要求 manager 再解析：bind 的等待者都已回覆之後才完成的改綁（manager 的 bind 執行緒已結束，不會再送 `DeviceOnline`；Python `_complete_drain` 的 bind 分支同樣自行 `_spawn_attach(target)`）。改綁的落盤失敗：bind 回例外、session 停在 `DETACHED`，由使用者的下一次操作或熱插接回（0.5.2 與 Python 相同；OD-63 parked 的既有契約以這個狀態為前置，`custody.rs` 的 DR-2(b)、DR-7）；只有 bind 等待期間同一 by_id 曾拔除又插回（`apply_bind` 清除拔除標記與欠重開之前記在 `PendingBindCommit::replugged`；`RELEASED` 期間不處理拔插，改記在 `BindWait::replug`）時才交 manager 再解析，因為這次插回不會再通知（Q5）。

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
| 已 `RELEASED`（沒有停止待決）時收到 clear | 只回 `ok:true`＋`released:true`，不解除釋出、不開埠。manager 送出前已查過一次，但 release 走優先通道，可能在查完之後才完成，所以 actor 必須再查一次（Python 在同一把鎖內檢查） |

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
- `update_devices` 的未消費預開、`close_parked_for_bind`：作業表項目比對 `Arc` 身分；`Opening` 只移除 token 屬於該作業的紀錄（`AttachOp::owns_record`）。其中 `update_devices` 的認領與移除在同一個臨界區，認領後紀錄必為 `Closing`，走不到「移除別人的 `Opening`」；比對保留為防禦。

### 5.5 bind 等在途工作逾時之後

bind 遇到在途工作（退休回條、保管紀錄或開埠）時最多等 3 秒。期限到了照既有契約回 `SESSION_RECOVERING`＋`drain_stalled`，不改綁，session 停在 `RECOVERING`。0.5.2 與 Python 之後沒有任何工作會讓它離開；0.5.3 改為：

1. 在途工作還沒都結算：停在 `RECOVERING`，由在途工作的終態推進。期間若有停止、拔除或改指，由它們的收尾離開（bind 之前是 `RELEASED` 者除外，見下方）。
2. 都結算之後：排一次寬限計時器（沿用 `DRAIN_TIMEOUT_MS`，3 秒，不另設數值）。寬限內狀態不變。
3. 寬限到期，清除 `drain_stalled`，並依下表離開：

| 情況 | 結果 |
|---|---|
| bind 之前是 `RELEASED`（例如 `RELEASED` 上的 `device.attach` 在途） | 回到 `RELEASED`，不自動接回 |
| 停止或等待期間最後的裝置事件是改指（`last_error` 為 `DEVICE_REBOUND_REQUIRED`） | `DETACHED`，不自動開新路徑（Q6） |
| 裝置在線 | `DETACHED` 並記欠重開 `Reattach`，隨即交 manager 再解析一次（Q5），接回原本的綁定 |
| 裝置不在線 | `DETACHED`＋`DEVICE_REMOVED` |
| 關閉未確認（D1 iii） | 不排計時器，照舊停在 `RECOVERING` 等人處理 |

bind 之前是 `RELEASED` 時，釋出一直沒有解除，`RECOVERING` 只是暫時的（`released_hold`）。期間的事件比照 `RELEASED`：

| 事件 | 結果 |
|---|---|
| `session.recover`（帶不帶 `--force`）、`session.clear` | 回 `ok:true`＋`released:true`，立即回到 `RELEASED`，不開埠；關閉未確認時保留 `drain_stalled` |
| 拔除、清單判定消失、改指 | 不改狀態，寬限到期回到 `RELEASED` |
| 重試 bind | 照常改綁，釋出欄位一起清掉 |
| `device.attach`、`session.attach` | 照其他 `RECOVERING` 回 `SESSION_RECOVERING` |

`RELEASED` 上的 `device.attach` 落盤失敗時狀態還原為 `RELEASED`。manager 送出落盤時已把釋出紀錄從記憶體 model 拿掉，而存檔寫的是整份 model，所以 actor 隨即再送一次落盤補回這筆紀錄；否則之後任何一次成功的存檔都會把它從 `state.json` 拿掉，重啟後就不再是 `RELEASED`。補寫又失敗時發一筆 WARNING（「釋出紀錄補寫失敗」，附 session 與原因），由下一次成功的存檔寫入。補寫還沒有結果或已失敗時，下一次 `device.release` 會真的存檔並回報結果，不直接回 `already_released`；`device.attach` 不因此被拒。

啟動時由 `state.json` 還原的釋出紀錄，在釋出解除之前保留整列原值，任何一次再存檔（補寫、`device.release` 重試、停止收尾）都沿用。`by_id` 尤其不得改記目前綁定的路徑：保護以紀錄的 `by_id` 為準，它可能是同一塊板的另一個路徑，改掉之後板子拔插、以原本的路徑出現時就不再受保護。只有原本是空的釋出者與時間會由之後的 `device.release` 補上；bind 逾時停在 `RECOVERING` 時再下 `device.release`，釋出者、時間、理由照這一次，`by_id` 仍是原值。

寬限期間使用者的操作照常生效，計時器到期後不再動作。寬限的用途是讓重試 bind 能直接改綁：如果結算當下就以舊綁定重新開埠，重試的 bind 又得取消並等待這次開埠，可能再次逾時。

## 6. 已知缺陷對照

| 編號 | 違反 | 根因（以本設計的語言描述） | 修法 |
|---|---|---|---|
| V053-decd40e-1 | Q1、Q2、Q4、Q5 | `pending_attach` 被 clear／shutdown 接管後沒有回覆，又被當成開埠在途，擋住之後所有開埠 | 5.2：`begin_stop` 不限種類回覆並取走 |
| V053-decd40e-2 | Q1 | clear 收尾後的再解析被 W6 拒絕時狀態已是 `ATTACHING`，沒有記下欠重開 | 5.3：拒絕時轉回欠重開 |
| V053-decd40e-3 | Q6 | `reattach_existing` 開埠失敗後不檢查作業是否有效就補送 `DeviceAttached` | 5.3 manager 端 |
| V053-decd40e-4 | Q1 | `external_accepted` 單調為真，壓掉之後才到的 `reattach_waiting` | 第 4 節：刪除 `external_accepted`，受理時歸零 `reattach_waiting` |
| A（BC-45） | Q5 | 一般拔除排空期間插回，`DeviceAttached` 在 `RECOVERING` 被忽略 | 5.1：排空期間記下插回，回條時設欠重開 |
| B | Q1 | `session.attach` 撞上 `retired_drains` 只改狀態為 `ATTACHING`，沒有欠重開 | 5.1：設 `Direct` |
| C | Q7 | `update_devices` 的未消費預開與 `close_parked_for_bind` 不比對 token 就移除 `Opening` | 5.4。manager 窮舉找到 `close_parked_for_bind` 這一處（7.2 第二個乘積；拿掉 token 比對時，最短為改綁離開、停在已結算未收尾 × [`device.attach`]）；`update_devices` 那一處不可達（5.4） |

窮舉另外找到的類別、各類的最短順序與對應的修正，見 7.1、7.2 的表。

## 7. 驗證：有界窮舉

驗收以窮舉為準（rulings v053「收斂規則」最後一段）。actor 層在 `crates/sw-core/tests/v053_convergence.rs`，manager 層在 `crates/sw-core/tests/v053_single_handle.rs`。範圍、模型的結果限制與沒有涵蓋的部分，詳見兩支測試的說明。數字都是除錯建置、本機單一測試行程。

### 7.1 actor 層：`v053_convergence_actor_exhaustive`

- **測試台**：`CoreHarness`。測試代替 manager 與 executor，所有非同步回應都是待送達項目，由窮舉決定先後：開埠（`OpenBridge`、`ClaimCustody`）、排空回條（`BeginDrain`）、落盤（`Persist`）、manager 的 attach 作業（`Reattach`、fallback session 的插回、bind 後的 `DeviceOnline`）、W6 外部 attach 的 worker、保管紀錄的關閉、登入。
- **動作**：
  - 送達任一待送達項目，並枚舉結果：開埠 Ok／Cancelled／NotFound／其他失敗／CloseBlocked（只在 manager 會回它時）；回條 closed:true／false；落盤成功／失敗；W6 offer／開埠失敗；保管關閉 closed:true／false；登入只有成功。
  - 外部事件：拔除、只有清單判定消失、插回同路徑、插回新路徑、改指、clear、recover、`recover --force`、`session.attach`、`device.attach`、release、shutdown、bind。
  - 計時器推進 4 秒（超過停止期限 3 秒、issue 300 重試 1 秒）。
- **起點**（25 個）：`READY`、`ATTACHED`、`DETACHED`（在線與離線）、`RELEASED`，各來源的開埠在途（熱插、`session.attach`、`device.attach`、落盤中的 `device.attach`、recover、黏著重開、issue 300 重試、出生即接管、W6 外部保管），fallback session 的變體，以及以前置順序推到的中間時點（一般拔除的排空在途、clear 收尾後等再解析、開埠成功後依 O2 退休而舊 handle 仍在關閉、落盤失敗之後、release 等退休回條且首次期限已過、bind 等在途工作而尚未逾時、`RELEASED` 上的 `device.attach` 落盤失敗後 bind 逾時）。
- **搜尋**：依深度 BFS。每個節點從起點重播，以「actor 在途標記快照＋測試台待送達項目＋檢查器簿記」去重。BFS 給出的就是最短順序。每條順序最多 3 個外部事件、總長最多 3 步（不含前置順序）。
- **檢查**：Q3 與重複回覆每一步都檢查。Q1、Q2、Q4、Q5、Q6，以及「不在 `RELEASED` 就不得帶 `released_by`／`released_at`／`released_reason`」在靜止時檢查：待送達項目清空、計時器推進到不再產生新工作。到深度上限的節點，以預設結果推進到靜止之後再檢查。被拒絕的 clear、attach、release（回 `SESSION_RECOVERING`）不改變 Q5／Q6 的簿記。
- **違反類別**：Q 編號＋終態簽章。每個起點、每類只保留第一條（最短）順序。

**未修的程式**（`348feab2` 的 `src/`，與本輪起點 `d973615c` 相同，只加上 manager 背景工作計數；測試檔為 `b0d34c6e` 版，尚無 bind 等待的起點）：23 個起點、42,371 個節點（各深度 23／346／3,966／38,036）、38.4 秒；21 類、159 條（起點×類別）。下表每類列出步數最少的一條（起點寫成「來源、是否 fallback、前置順序」），「解決」欄是對應的設計段落（類別與修正不是一對一追蹤，同一個修正常解掉多類）：

| 數量 | 類別 | 最短順序（起點 → 順序） | 解決 |
|---|---|---|---|
| 13 | Q1 停在 `ATTACHING` | （W6 外部保管，fallback）→ recover、W6 開埠失敗 | 5.1 recover×W6 設 `Direct`；decd40e-2 |
| 18 | Q1 停在 `RECOVERING` | （`RELEASED`）→ `device.attach`、bind、clear；其中 15 條是 bind 等待逾時 | 5.2 停止等待者；5.1 orphaned bind 再解析；5.5 |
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

**修正後**：24 個起點、49,658 個節點（各深度 24／362／4,347／44,925）、43.2 秒，0 個違反。

### 7.2 manager 層：`v053_convergence_manager_exhaustive`

- **測試台**：`ManagerRig`，真的 `SessionManager`，加上可暫停開埠的假裝置與既有的暫停點：`block_open`（登記後開啟中）、pre-take hook（登記前）、`external_attach_pre_register_hook`、`finish_attach_op_pre_lock_hook`（作業收尾）。
- **第一個乘積，在途開埠**：來源（熱插、`device.attach`、issue 300 重試、出生即接管、黏著重開、W6 外部 attach）× 停住的位置 × 停住期間 1～2 個事件（拔除、插回同路徑、插回新路徑、改指、clear、release；相鄰不重複、新路徑最多一次、release 只在最後）× 放行後開埠的結果（成功；停在開啟中者另有 NotFound）× W6 作業收尾停住時是否再送 clear。共 551 格。
- **第二個乘積，未消費預開與佔位退休（OD-63）**：COM0 已綁到這塊板，handle 由佔位的 `device.attach` 開著。共 355 格。
  - 未消費預開（退休與改綁都落盤失敗，handle 為 parked）：關閉者（改綁離開、release、拔除、改指）× 停住的位置（關閉 handle 途中；已結算、還沒收尾作業表）× 停住期間 1～2 個事件，加上沒有關閉者、事件直接作用在 parked handle 的格子。
  - 退休途中：退休的落盤已有結果（成功或失敗）、交接作業還沒收尾，期間 COM0 改綁成功，再加 0～2 個事件。
  - 事件是 `session.attach`、`device.attach`、clear、release、拔除、插回同路徑、改指；相鄰不重複，release 只在最後，新路徑最多一次。關閉者是裝置事件時，停住期間只送 RPC（理由見 7.3）。
- **靜止**：背景工作計數歸零、作業表為空、帳本沒有紀錄、狀態不是 `ATTACHING`／`RECOVERING`，actor 屏障（`GetState`）之後再確認一次。輪詢加期限只當安全網，期限到記為違反，不作通過判定。
- **檢查**：Q1、Q2（RPC 沒有回覆）、Q3（時序中同時開啟的 handle 數）、Q4（殘留作業、帳本紀錄、背景工作）、Q5（消失又出現、改綁或 clear 受理後裝置在線卻 0 handle；或之後開埠超過一次，失敗的開埠可以再補一次；或靜止時存活的 handle 不是開在裝置目前的路徑，這一條不論有沒有重開的義務都查）、Q6（改指後沒有新的使用者操作卻開了新路徑）、Q7（停在開啟裝置時登記的 `Opening`，在它自己結算之前從帳本消失或換 token）。被拒絕的 clear 與 attach 不改變 Q5／Q6 的判定。「超過一次」只算事件之後才發出的開埠：事件到達前已發出、還沒嘗試開啟裝置的那一次，之後仍會開啟再依 O2 關閉，不算重開；改綁離開之後板子由別的 session 接手，也不算。
- **Q6 的範圍**：BC-40 保護的是開埠在途時的改指，所以第二個乘積裡，改指當下沒有開埠在途時不要求 session 停在 `DETACHED`（parked handle 改指後以新路徑接回是既有行為，`custody.rs` 的 DR-2(a)），也不要求一定接回；兩種結果都接受。
- **計時器**：假時鐘不會自己走。第二個乘積在背景工作都結束、但還沒靜止或還有 RPC 沒回覆時，每次推進 100 ms、最多 4 秒：`device.attach` 遇到還沒交給 actor 的開埠時，回覆與之後的重開由 500 ms 一次的 `CustodyPoll` 補收。推進之後再判定一次靜止。

**未修的程式**（同 7.1 的基準）：551 格、216.0 秒（違反的格子要等到安全網期限才結束），4 類、77 格：

| 類別 | 最短格子 | 解決 |
|---|---|---|
| Q1 停在 `ATTACHING` | `device.attach` × 開啟中停住 × [clear] × 成功 | decd40e-1 |
| Q2 device_attach 沒有回覆 | 同上 | decd40e-1 |
| Q5 插著卻不接 | `device.attach` × 開啟中停住 × [clear] × NotFound | decd40e-1；第 8 節第 4 項 |
| Q6 改指後自動開新路徑 | W6 外部 attach × 開啟中停住 × [改指] × NotFound | decd40e-3 |

decd40e-4 的格子（W6 外部 attach × 開啟中停住 × [改指] × 成功 × 收尾停住時再送 clear）在 Q1 類內。

第二個乘積是在上述類別都修完之後（`327748b4` 的 `src/`）才加入的，又找到下列缺陷：

| 類別 | 最短格子 | 解決 |
|---|---|---|
| Q1 停在 `RECOVERING`（14 格）、Q2 release 沒有回覆（2 格） | parked × 改綁離開、停在關閉途中 × [release] | 第 4 節：移出作業時結算 release 的等待 |
| Q4 殘留作業、殘留帳本紀錄（各 1 格） | parked × 沒有關閉者 × [`session.attach`] | 第 4 節：手動 attach 遇到未消費預開 |
| Q5 插著卻不接（21 格） | parked × 改指、停在已結算 × [clear] | 第 4 節：改指與目前路徑的開埠 |

「重開不只一次」的檢查是最後才加入 manager 層的（actor 層一開始就有），在 `6ece8cd1` 的 `src/` 上又找到 1 類、5 格：

| 類別 | 最短格子 | 解決 |
|---|---|---|
| Q5 重開不只一次（5 格） | parked × 改指、停在關閉途中 × [clear] | 第 4 節：改指與目前路徑的開埠 |

佔位退休的起點另外量：在修正後的程式上只拿掉交接的處理（第 4 節「佔位退休的交接」），以停住期間 1 個事件跑該起點的 181 格，得到 7 類、23 格：

| 類別 | 格數 | 最短格子 |
|---|---|---|
| Q1 停在 `ATTACHING` | 3 | 退休落盤成功 × [`session.attach`] |
| Q1 停在 `RECOVERING` | 2 | 退休落盤成功 × [release] |
| Q2 device_attach 沒有回覆 | 2 | 退休落盤成功 × [`device.attach`] |
| Q2 session_attach 沒有回覆 | 2 | 退休落盤成功 × [`session.attach`] |
| Q4 殘留 attach 作業 | 4 | 退休落盤失敗 × 沒有事件 |
| Q4 殘留帳本紀錄 | 9 | 退休落盤成功 × 沒有事件 |
| Q5 插著卻不接 | 1 | 退休落盤失敗 × [插回同路徑] |

**修正後**：906 格、29.9 秒，0 個違反。

### 7.3 沒有涵蓋的部分

- actor 層：登入失敗、reboot recovery、self-test、console、互動 lease、FLASHING；改綁到另一塊板（BC-34，由 `i420_*` 涵蓋）；OD-63 佔位 attach（由 manager 層的第二個乘積涵蓋）、一般開埠因 by_id 被別人持有而 `CloseBlocked`（同左，另有具名回歸 `v053_attach_notice_absorbed_by_blocked_open_is_not_lost`）、交接凍結、`ClaimByIdForRelease` 的非空認領；持有 bridge 時的 recover（會先走 TX 作業，測試台不執行命令作業）。
- manager 層：關閉失敗、recover（actor 層涵蓋）、shutdown（由 `v053_single_handle_replug_yields_to_stop` 涵蓋）；落盤失敗與改綁只以第二個乘積的起點與關閉者出現。第一個乘積中，熱插等來源的作業收尾停住格子不產生：它們的 attach worker 只送通知、在開埠停住點之前就已收尾。
- manager 層的「重開不只一次」有寬限：事件到達時若還有已發出、未嘗試開啟裝置的開埠，或正在結算而可能再開的工作，上限多放一次（事件前的那一次）。這些格子若真的多開一次，manager 層可能抓不到，由 actor 層（以發出時點計、沒有寬限）涵蓋。
- 兩個裝置快照同時處理不在範圍內：產品以 `pump_lock` 把 `update_devices` 序列化（唯一例外是 daemon 啟動時的初次掃描，早於 watcher 與 RPC）。RPC 與裝置事件的重疊在範圍內。
- 改指的通知與「開埠已由 actor 發出、還沒登記到帳本」之間有極短的窗口：`Inner::opening_at` 看不到這次開埠，改指照 Q6 取消它，收斂為 `DETACHED`＋`DEVICE_REBOUND_REQUIRED`，由使用者的下一次操作接回。
- 計時器只推進固定的 4 秒；登入等待、bind 等待與 bind 逾時後的寬限（各 3 秒）在這個步長內都會到期，兩個計時器都還沒到期的先後順序不在範圍內。

### 7.4 數字與深度

| 測試 | 深度 | 程式 | 規模 | 時間 | 結果 |
|---|---|---|---|---|---|
| actor | 3（預設） | 未修（23 個起點） | 42,371 節點 | 38.4 秒 | 21 類、159 條 |
| actor | 3（預設） | 修正後（24 個起點） | 49,658 節點 | 43.2 秒 | 0 |
| actor | 4（`SW_V053_CONV_DEPTH=4`） | 修正後（24 個起點） | 264,095 節點（第 4 層 214,437） | 304.3 秒 | 0 |
| actor | 3（預設） | 加入「`RELEASED`、bind 逾時」起點，修正前 | 51,451 節點 | 22.8 秒 | 1 類（`RELEASED` 欄位殘留）、1 條 |
| actor | 3（預設） | 同上，修正後（25 個起點） | 51,256 節點 | 24.8 秒 | 0 |
| actor | 4 | 同上，只跑新起點 | 7,648 節點 | 29.2 秒 | 1 條，屬檢查器簿記（下方說明） |
| manager | 2（預設） | 未修（只有第一個乘積） | 551 格 | 216.0 秒 | 4 類、77 格 |
| manager | 2（預設） | 修正後（兩個乘積） | 906 格 | 29.9 秒 | 0 |
| manager | 3（`SW_V053_MGR_DEPTH=3`） | 修正後（兩個乘積） | 3,571 格 | 118.5 秒 | 0 |

**深度怎麼定**：兩支的預設深度（actor 3 步、manager 停住期間 2 個事件）合計約 73 秒，符合 90 秒的預算；加一層的版本由環境變數開啟、手動執行。修正過程中加一層找到的新類別都已處理：

- (a) actor 深度 4：已逾時的 release 停止上加入的 shutdown，關閉未確認之後永遠沒有回覆。一度改為立即回 `DRAIN_STALLED`，但與既有契約 DR-4(b)（關閉回條失敗時不回覆 shutdown）衝突，已退回；shutdown 是 daemon 停止序的內部事件，關閉未確認時照 0.5.2 不回覆，檢查器對它的 Q2 改為「最多一次、不得 `ok:true`」（第 8 節第 2 項）。
- (b) actor 深度 4：clear、release、clear、開埠 Cancelled。這是模型假象：被拒絕的 release 在模型裡仍取消了開埠。修正模型：release 只在沒有停止待決時取消開埠（對應 `release_request_with_ack` 與 `route_after_release_settle`）。
- (c) actor 深度 4：`RELEASED` 上 `device.attach` 在途時 bind、改指、計時器（Q6）。追蹤確認是 bind 等待逾時之後的結果，由 5.5 解決。
- (d) manager 深度 3：W6 外部 attach × 開啟中停住 × [插回同路徑、改指、clear]（Q1 停在 `ATTACHING`）。clear 收尾的再解析撞上還在收尾的作業時沒有記下，修正：5.3，`is_open_blocked` 分支與在途去重一樣記 `reattach_waiting`。
- (e) actor 深度 4：（各來源的開埠在途）→ bind、拔插、開埠成功、改綁落盤失敗（Q5，7 條）。改綁落盤失敗一律再解析會破壞 OD-63 parked 的既有契約（第 8 節第 5 項），改為只在 bind 等待期間同一 by_id 曾拔除又插回時再解析（5.1）；issue 300 重試起點的那一條走 bind 接手在途開埠的路徑，插回記在 `attach_seen_during_open_stop`，同樣在結算時轉成欠重開交給 `apply_bind`。
- (f) manager 深度 3，第二個乘積：parked × 改綁離開、停在已結算 × [`device.attach`、改指、拔插]（Q5）。插回的要求登記在正由 bind 關閉的作業上，作業移出時遺失。修正：第 4 節，`close_parked_for_bind` 帶回要求。
- (g) manager 深度 3，第二個乘積：退休途中 × [拔插、`device.attach`、改指]（Q6，落盤成功與失敗各 1 格）。已因改指取消的交接作業收尾時仍通知 session。與 decd40e-3 同型，修正：第 4 節，取消的作業不再代為通知。
- (h) actor 深度 4，加入「`RELEASED`、bind 逾時」起點之後（只跑這個起點）：① 又一次 bind 等待中、拔插、改綁落盤失敗（Q5）：`RELEASED` 期間不處理拔插，插回沒有人記得，改記在 `BindWait::replug`（5.1）。② 又一次 bind 等待中、clear、改綁落盤失敗（報成 Q5）：這個 clear 回 `released:true`、依 5.2 什麼都不做，檢查器卻仍記成欠一次重開；最後停在 `DETACHED` 符合第 8 節第 5 項。這是檢查器的簿記差異，不是產品缺陷，檢查器未改。其餘起點沒有重跑深度 4。

修正後再加一層，兩支都是 0 個違反，沒有新的類別，因此預設深度定為 actor 3 步、manager 2 個事件。actor 深度 5 沒有跑（依節點成長估計超過 20 分鐘）。

### 7.5 檢查器抓得到缺陷的證據（突變）

在 `converge` 各拿掉一個步驟（第 5 節的編號），以預設深度跑 actor 窮舉，每一個都轉紅：

| 拿掉的步驟 | 類別數／條數 | 轉紅的類別 |
|---|---|---|
| 1 拔除標記 | 5／17 | Q1 停在 `ATTACHING`、Q4 殘留 `open_removal`（2 類）、Q5 不接、Q5 重開不只一次 |
| 2 已有 bridge 時清除標記 | 1／18 | Q3 同時兩個 handle |
| 2 不是 `ATTACHING` 時清除 `reattach_pending` | 2／16 | Q4 殘留 `reattach_pending`、Q5 不接 |
| 3 喚醒 bind 等待者 | 1／6 | Q2 沒有在途工作卻仍有 bind 在等 |
| 4 bind 逾時後的結算 | 2／21 | Q1 停在 `RECOVERING`、Q5 不接 |
| 5 欠重開 `Reattach` | 3／47 | Q1 停在 `ATTACHING`、Q4 殘留 `owed_reopen`、Q5 不接 |
| 5 欠重開 `Direct` | 3／41 | 同上 |

這次突變改了兩處：第 2 步原本另有「`RELEASED` 時清除欠重開」，拿掉後沒有差異，確認是多餘的，已刪除。第 3 步原本不會轉紅（逾時寬限會蓋掉白等的時間），因此檢查器加上「沒有在途工作時不得仍有 bind 在等」，每一步都查。

manager 層：拿掉 `close_parked_for_bind` 的 token 比對會轉紅（Q7）；拿掉 `update_devices` 的 token 比對仍是綠的，因為讀取與移除在同一個臨界區內，中間換不了 token，這個比對只是防禦。拿掉佔位退休的交接處理會轉紅（7.2 的表）。

## 8. 規則允許的停留與待裁決（SPEC-GAP）

1. **bind 等在途工作逾時（已依 Q1 原文實作，請追認寬限）**：做法見第 5.5 節。`drain_release.rs` 的 `wp510r_r3_p8_7bb9935_accept_custody_rejected_when_state_would_not_open`、`wp510r_r3_p8_566d90b_bind_retired_receipt_timeout_reports_recovering_stalled` 與 `session_manager.rs` 的 `gpx_bind_timeout_from_released_session_sets_recovering` 都斷言在途工作結算後 session 仍是 `RECOVERING`；加上寬限後這些斷言不必改。如果不要寬限，結算當下就離開也符合 Q1，但要改這三支的斷言。
2. **關閉未確認（D1 iii）**：關閉回條 `closed:false` 時 session 可以停在 `RECOVERING`、停止待決與欠重開可以保留、shutdown 可以不結束 actor；等待中的 RPC 仍恰好回覆一次。shutdown 的等待者例外：`ControlEvent::Shutdown` 是 daemon 停止序的內部事件、不是用戶端 RPC，既有契約 `drain_release.rs` 的 `wp510r_r3_dr4_shutdown_retired_close_failure_reports_not_drained`（DR-4(b)）規定關閉回條失敗時不回覆，manager 的 `shutdown_phase2` 以期限判為未排空（只有 `ok:true` 算排空）；此時 actor 也不會結束，提早回覆不會讓停止序更快。窮舉只對 `close_unconfirmed` 豁免 Q1、Q4、Q5，以及 shutdown 等待者的 Q2 改為「最多一次、且不得回 `ok:true`」。本輪一度讓 shutdown 在關閉未確認時立即回 `DRAIN_STALLED`，與 DR-4(b) 衝突，已退回 0.5.2 的行為。
3. 5.2 的「停止已逾時或關閉未確認時 release、clear、bind 的等待者立即回覆」與「改指的停止待決時 clear 不併入」為新的回覆時機（Python 對應 `clear_session`／`bind_session` 遇待決 drain）。
4. clear 時在途開埠以 NotFound／其他失敗結束，視為 clear 之後的那一次開埠（不再另開）。
5. 第 5.1 節末的直接再解析（bind 的等待者已由期限回覆之後才完成的改綁；bind 等待期間曾插回而改綁落盤失敗）。沒有插回的改綁落盤失敗不再解析、session 停在 `DETACHED`（0.5.2 與 Python 相同）：本輪一度改為落盤失敗一律再解析，會讓 manager 立刻認領 OD-63 parked 的 handle，與 `custody.rs` 的 `gpx_bound_parked_unplug_close_replug_not_overwritten`、`test_dr2_b_release_bound_session_waits_parked_unplug_close`、`test_parked_continuation_spawn_attach_claims_same_token_and_settles_on_open_close` 的前置（parked 未被取走）衝突，已退回。窮舉的模型因此補上 manager `clear()` 的 F98 再解析（clear 回 `DETACHED` 時 `spawn_attach_with`），否則「bind 落盤失敗之後 clear」會被誤判為 Q5。
6. manager 的 clear 在 `DEVICE_REBOUND_REQUIRED` 時不再解析；被取消開埠的結算中改指寫 `DEVICE_REBOUND_REQUIRED`（Python `_detach_by_id` 對沒有 bridge 的 session 寫原因）。
7. BC-34 H9：板子改歸宣告的 target 後，原動態 session 依 O4 寫 `DEVICE_REMOVED`（編排者核准改寫三支 `i420_h9_*` 的預期）。
8. 改指後 handle 還在佔位退休的交接作業手上時，收斂為 `DETACHED`＋`DEVICE_REBOUND_REQUIRED`，不自動開新路徑（與 W6 外部 attach 途中改指相同）。parked handle 改指則照 DR-2(a) 以新路徑接回。規則沒有逐字區分這兩種情況，窮舉兩種結果都接受。
9. 兩支窮舉的判定約定（規則沒有逐字寫明）：
   - 被拒絕的 clear、`session.attach`、`device.attach`（`ok:false`）與因另一個停止待決而被拒絕的 release 不是已生效的操作，不產生 Q5 的義務，也不解除 Q6 的保護。
   - Q5 的「恰好一次」指事件之後才發出的開埠；其中失敗的可以再補一次（issue 300 的重試、`Direct` 重開）。
   - 仍持有 bridge 時（例如只有裝置清單判定消失又出現）不需要重開。
   - 改指之後使用者明確要求連線（clear、attach、recover、bind 被受理）或裝置再次插回，Q6 的保護結束。
10. BC-45 讓「斷線後馬上插回」不再停在 `DETACHED`，`i264_half_line.rs` 的 `i264_old_epoch_key_report_does_not_close_new_gate` 與 `i264_old_epoch_enter_report_does_not_open_human_line` 原本以那個停留為中間步驟，改為等自動重連後的 `READY`。「舊 writer 回報前不得開新連線」「舊連線只關閉一次」「只開一條新連線」三項斷言保留。
