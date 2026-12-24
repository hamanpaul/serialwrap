> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

> **更正：codex 額度用完，本次實際審查者為 agy gemini-4-neon-xhigh**（2026-12-24 編排者依額度調派）

I am running the contract, error-code generator, and policy checks; waiting for `policy_check` to finish before proceeding to the Rust test and Windows cross-check commands.
Waiting for the `sw-core` acceptance test suite (`task-108`) to complete before running the `sw-daemon` tests and Windows cross-check sequentially.
Waiting for the `sw-daemon` tests (`task-116`) to finish before running the Windows cross-check (`cargo check --target x86_64-pc-windows-gnu`).
Waiting for `test_rust_contract_coverage.py` and `test_contracts_catalog.py` (`task-126`) to complete.
## A 前輪 finding 核對

無（第 1 輪審查因 agy 429 與 sol 逾時未產出報告）。

## B 新發現

### 審查清單逐點結果（與實跑命令／最後一行）

- **增量範圍備註**：本輪修正 `4fc4c77e..decd40e0`（`10410b3c`、`ad9b8771`、`decd40e0`）針對 `PendingCommit::Attach` 落盤成功後拔除／清單消失的 `last_error` 清除與規格同步本身未引入新缺陷；惟第 1 輪（`05de19d5..4fc4c77e`）未完成任何審查，依編排者本項審查清單（優先於一般增量規則）逐項檢視整支 `fix/v053-single-handle` 分支（`05de19d5..decd40e0`），在 `00df9898` 與 `4fc4c77e` 發現 3 項 High 與 1 項 Medium 實害缺陷（見下方 `V053-decd40e-1`～`V053-decd40e-4`）。

0. **登記範圍與契約測試**：
   - `crates/sw-core/tests/v053_single_handle.rs` 新增的 8 個節點、L1 鎖與 `coverage_map` 登記依規則列於「既有碼待辦」，不列為 finding。
   - 實跑契約與誤差碼產生器 pytest：`tests/test_rust_error_codes_gen.py`＋`tests/test_rust_error_codes_gen_guards.py` 全綠；`tests/test_rust_contract_coverage.py`＋`tests/test_contracts_catalog.py` 僅豁免清單中的三支釘值測試紅燈，其餘 230 項全綠。
1. **自行構造 ≥ 5 個事件順序（追查雙 handle／拔除被忽略／停在錯誤狀態）**：
   - 順序 1（`AttachRpc` × 拔→插→`session.clear` 或 `clear`→拔→插）：**發現缺陷（`V053-decd40e-1`）**，`begin_stop` 未取走 `pending_attach`，原 attach RPC 永不回覆、O3 重插接回失敗，且 `open_in_flight()` 永久為真使 session 卡死。
   - 順序 2（fallback session × 開埠在途→拔→插→O2 退休 handle 關閉中→`session.clear`）：**發現缺陷（`V053-decd40e-2`）**，`begin_external_attach` 拒絕時漏掉 `reattach_pending && state == Attaching`，`WorkerStopped` 後 session 永久停在 `ATTACHING` 且 0 handle。
   - 順序 3（fallback session × `External` 開埠中→改指→`open_exclusive(舊路徑)` 回 `Err(NotFound)`）：**發現缺陷（`V053-decd40e-3`）**，違反 issue 384 自動開啟新路徑。
   - 順序 4（fallback session × `External` 接受外部 attach→改指中止或送出 offer 後 `clear` 撞上原 worker 收尾）：**發現缺陷（`V053-decd40e-4`）**，`op.external_accepted` 壓掉新到的 `reattach_waiting`，session 永久停在 `ATTACHING` 且 0 handle。
   - 順序 5（`Hotplug` 開埠中→`DeviceMissing`→無 `DeviceDetached` 直接 `DeviceAttached(新路徑)`→`BridgeOpened(Ok)`）：已核對安全，`note_open_replugged` 記下重插，舊 handle 退休關閉後重開新路徑一次，最多 1 個 handle。
   - 順序 6（`Hotplug` 開埠中→拔除→`BridgeOpened(Ok)` 進 `retired_drains`→插回 #1→再拔 #2→再插 #2→`WorkerStopped`）：已核對安全，無雙 handle、最終重開最新路徑一次。
   - 順序 7（`AttachCommit` 於 `RELEASED`→拔→插→落盤成功／失敗）：已核對安全，落盤成功離開 `RELEASED` 並清除原 `RELEASED` 錯誤後收斂重接；落盤失敗還原 `RELEASED` 且關閉 handle。
2. **O2 立即關閉與 release、shutdown、外部保管（flash）交錯**：
   - **release**：`open_removal` 期間或 `retire_opened_bridge` 進 `retired_drains` 後收到 `device.release`，`begin_stop(Release)` 清 `reattach_after_settle` 並等 `retired_drains` 回條後才進 `RELEASED`（關閉失敗則依 T-1 轉 `DRAIN_STALLED`），不會提前釋放也不會重開。
   - **shutdown**：`open_removal`／`retired_drains` 期間 `shutdown` 會等在途開埠與退休 handle 關閉完畢；但 `AttachRpc` 在途時收到 `Shutdown` 同受 `V053-decd40e-1` 影響（`pending_attach.reply` 未回覆即隨 actor 結束而 drop）。
   - **flash 與外部保管**：`flash_probe_verdict`（[flash.rs](file://crates/sw-core/src/session_core/flash.rs#L53-L80)）要求 `state ∈ {READY, ATTACHED}`、`conn_epoch == active_epoch` 且 `!flash_by_id_draining()`（含 `!retired_drains.is_empty()`），`flash_critical_skips_detach` 亦限 `READY | ATTACHED`，故 O2 開埠在途與退休排空期間不會與 flash 競態；外部保管（W6／`StickyBirth`）於 `V053-decd40e-2`～`4` 存在上述三處缺口。
3. **384、300、281 退步檢查**：
   - `i384_rebound_convergence`（5/5）、`reattach_retry_i300`（16/16）、`reattach_retry_rpc`（4/4）與 `dispatch` 中的 `issue281_*` 案例皆實跑全綠；`i384_rebound_convergence.rs` 僅將 `After::Gone` 的既有待辦改對齊 O4（`DEVICE_REMOVED`）。
   - 但 `00df9898` 新增 `custody_owner_attached_locked` 後，與 `reattach_existing` 的開埠失敗分支交互引入 issue 384 退步（詳見 `V053-decd40e-3`）。
4. **實跑驗收第 2、3 項（HEAD=`decd40e0`，工作樹乾淨，使用 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-single-handle-target` 與排隊工具）**：
   - **驗收第 2 項（`sw-core` 9 支）**：
     命令：`~/b-log/rust-refactor/exec/v053/bin/heavy-slot serialwrap-v053 nice -n 10 cargo test --locked -p sw-core --features test-fakes --test v053_single_handle --test i384_rebound_convergence --test session_manager --test session_core --test custody --test drain_release --test drain_release_e2e --test reattach_retry_i300 --test command_exec`
     各檔結果與最後一行（RC=0）：
     - `command_exec`: `test result: ok. 564 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 11.60s`
     - `custody`: `test result: ok. 76 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 55.06s`
     - `drain_release`: `test result: ok. 221 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.28s`
     - `drain_release_e2e`: `test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.35s`
     - `i384_rebound_convergence`: `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s`
     - `reattach_retry_i300`: `test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.07s`
     - `session_core`: `test result: ok. 90 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.29s`
     - `session_manager`: `test result: ok. 152 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.69s`
     - `v053_single_handle`（最後一行）: `test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.81s`
   - **驗收第 2 項（`sw-daemon` 3 支）**：
     命令：`~/b-log/rust-refactor/exec/v053/bin/light-slot cargo test --locked -p sw-daemon --all-features --test dispatch --test reattach_retry_rpc --test event_lifecycle`
     各檔結果與最後一行（RC=0）：
     - `dispatch`: `test result: ok. 242 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 13.42s`
     - `event_lifecycle`: `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.38s`
     - `reattach_retry_rpc`（最後一行）: `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.46s`
   - **驗收第 3 項（Windows cross-check）**：
     命令：`~/b-log/rust-refactor/exec/v053/bin/light-slot cargo check --locked --target x86_64-pc-windows-gnu -p sw-core -p sw-daemon --all-features`
     最後一行（RC=0）：`Finished \`dev\` profile [unoptimized + debuginfo] target(s) in 3.39s`
   - **驗收第 3 項（契約與政策檢查）**：
     - `python3 -m tools.contracts check` → 最後一行（RC=0）：`{"findings":[],"ok":true,...,"session_last_error":{"catalog_total":34,"dynamic_prefix":3,"emitted":34,"named":31,"terminal":16}}}`
     - `python3 scripts/rust/gen_error_codes.py --check` → 最後一行（RC=0）：`gen_error_codes --check: OK`
     - `python3 -m policy_check --repo .` → 摘要（RC=0）：`pass: 25, fail: 0, warn: 2`（R-19、R-22），最後一行：`133 code(s) across 2 namespace(s) documented.`
   - **定向契約 pytest（核對清單第 0 項）**：
     - `~/b-log/rust-refactor/exec/v053/bin/light-slot python3 -m pytest -q tests/test_rust_error_codes_gen.py tests/test_rust_error_codes_gen_guards.py` → 最後一行（RC=0）：`10 passed in 0.32s`
     - `~/b-log/rust-refactor/exec/v053/bin/light-slot python3 -m pytest -q tests/test_rust_contract_coverage.py tests/test_contracts_catalog.py` → 最後一行：`3 failed, 230 passed, 2 warnings in 137.25s (0:02:17)`（3 failed 全為清單第 0 項豁免之三支釘值測試）

---

### 新發現清單

- **V053-decd40e-1 [High]** [crates/sw-core/src/session_core.rs:2601](file://crates/sw-core/src/session_core.rs#L2601-L2612) — `begin_stop` 建立 `pending_open_stop` 時僅於 `StopKind::Release | StopKind::Rebound` 取走並回覆非佔位 `pending_attach`，在 `StopKind::Clear`、`StopKind::Shutdown`（以及 `session.attach`／`recover` 把狀態轉成 `ATTACHING` 後直收 `DeviceDetached(Removed)` 進 `StopKind::Removed`）時未清理 `pending_attach`；而 `bridge_opened_inner`（[session_core.rs:4988](file://crates/sw-core/src/session_core.rs#L4988)、[L5126](file://crates/sw-core/src/session_core.rs#L5126)）走 `pending_open_stop` 分支後永不觸碰 `pending_attach`。（觸發於 `00df9898` 新增之 `begin_stop:2492`、`device_attached:4840`、`resume_after_removal:5448`、`finish_pending_open_stop:5664`；`v053_single_handle.rs:879` 的 clear 表漏測 `Source::AttachRpc`，`L865` 的 shutdown 表未檢查 `w.waiter`。）
  - **具體失敗情境**：
    1. `DETACHED` session 收到 `device.attach`（`Source::AttachRpc`，`pending_attach = Some(reply_A)`、`open_real_path = Some(REAL_PATH)`）→ 拔除 → 插回 `REAL_PATH` → 收到 `session.clear`（或 `clear` → 拔 → 插）→ 原開埠結算（`BridgeOpened(Ok)` 經 `WorkerStopped` 或 `BridgeOpened(Err(Cancelled))`）。
    2. **預期**：`reply_A` 收到 `SESSION_RECOVERING`、`pending_attach` 清除；`clear` 收斂後依 O3 以 `REAL_PATH` 重新開埠一次，無殘留在途標記。
    3. **實際**：`reply_A` 永不回覆（RPC 逾時）；`self.pending_attach` 永久殘留，導致 `open_in_flight()` 與 `actor_open_path()` 永久為真——`finish_pending_open_stop` 設了 `reattach_after_settle = true` 卻立刻被 `resume_after_removal:5448` 因 `open_in_flight() == true` 清掉而不接回（違反 O3）；`BridgeOpened(Ok)` 路徑中 `worker_stopped` 發出的 `Effect::Reattach` → `DeviceAttached` 亦被 `device_attached:4840`（`actor_open_path().is_some()`）丟棄；之後所有 `DeviceAttached`／`device.attach`／`session.attach`／`session.recover`／`reprobe_tick`／`session.bind` 全部被擋，下一次 `device.release` 或 `shutdown` 會為已不存在的開埠建 `pending_open_stop` 並永遠 `DRAIN_STALLED`。
    4. 同理，`Source::AttachRpc` → 拔除 → `Shutdown` 時，`reply_A` 隨 actor 結束被 drop 而不回覆結構化錯誤（呼叫端收到 `session actor stopped`／`EXCEPTION`，與 `AttachCommit` 於 [session_core.rs:3102](file://crates/sw-core/src/session_core.rs#L3102) 及 Python `attach_device:3587` 回 `SESSION_RECOVERING` 不符）。
  - **確切修法**：在 [crates/sw-core/src/session_core.rs:2601](file://crates/sw-core/src/session_core.rs#L2601) 建立 `pending_open_stop` 時移除 `matches!(kind, StopKind::Release | StopKind::Rebound)` 限制，改為只要 `self.pending_attach.as_ref().is_some_and(|pending| pending.placeholder.is_none())` 一律 `take()` 並回覆 `self.session_recovering_reply(now)`（對齊 `state_committed:3102` 與 Python `attach_device:3581-3631`）；並於 `v053_single_handle.rs` 補上 `AttachRpc × {clear→拔→插, 拔→插→clear}` 與 `shutdown` 驗證 `w.take_reply()` 的測試格。

- **V053-decd40e-2 [High]** [crates/sw-core/src/session_core.rs:5955](file://crates/sw-core/src/session_core.rs#L5955-L5964)（併見 [session_core.rs:5450](file://crates/sw-core/src/session_core.rs#L5450)）— `00df9898` 在 `begin_external_attach` 拒絕外部 attach 時新增的延後接回分支只檢查 `self.state == SessionState::Detached`，漏掉 `session.clear`／`recover --force` 收尾後的狀態 `self.reattach_pending && self.state == SessionState::Attaching`（同檔 `can_accept_external:6386` 明確承認此狀態）。
  - **具體失敗情境**：
    1. `profile_source == "fallback"`（且 `templates` 非空）的 session 在開埠在途時拔除再插回，接著 `BridgeOpened(Ok(E1))` 觸發 O2 立即關閉：`retire_opened_bridge(E1)` 將 E1 放進 `retired_drains` 並送出 `AdoptBridge(E1)`（將帳本紀錄移除）＋`BeginDrain`，此時舊 handle E1 仍在背景關閉中（尚未收到 `WorkerStopped(E1)`），actor 為 `DETACHED`、`retired_drains = [E1]`、`reattach_after_settle = true`。
    2. 在 `WorkerStopped(E1)` 到達前收到 `session.clear`（或 `session.recover --force`）：`begin_stop(Clear)` 清除 `reattach_after_settle = false`，因 `open_in_flight() == false` 且 `Clear` 不等 `retired_drains`，走 `finish_stop_without_worker(Clear)` → `request_reattach` 設 `state = ATTACHING`、`reattach_pending = true` 並發出 `Effect::Reattach`。
    3. `Effect::Reattach` 呼叫 `spawn_attach_with(after_clear = true)`，帳本已無 E1 紀錄故啟動 `attach_worker` → `reattach_existing` 呼叫 `BeginExternalAttach`；actor 因 `!retired_drains.is_empty()` 令 `can_accept_external` 回 `false`，且因 `self.state == SessionState::Attaching`（非 `Detached`）跳過 `L5955` 的 `else if`，回 `ok: false` 而未設 `reattach_after_settle`；`attach_worker` 結束。
    4. 隨後 `WorkerStopped(E1, handle_closed = true)` 到達，清掉 `retired_drains`，但 `reopen_after_retired` 與 `reattach_after_settle` 皆為 `false`。
    5. **預期**：E1 關閉確認後重新 attach 至在線裝置。**實際**：session 永久停在 `state = ATTACHING`（`reattach_pending = true`）、0 handle、0 在途開埠，後續 `device.attach`／`session.attach` 亦因 `attach_inflight == true`（`L4384`）僅回 `ok: true` 而不開埠。
  - **確切修法**：將 [crates/sw-core/src/session_core.rs:5955](file://crates/sw-core/src/session_core.rs#L5955) 條件改為 `(self.state == SessionState::Detached || (self.reattach_pending && self.state == SessionState::Attaching))`，並在該分支內將 `self.reattach_pending = false` 再設 `self.reattach_after_settle = true`（避免 `resume_after_removal:5450` 把 `self.reattach_pending` 視為 `superseded` 而清掉 `reattach_after_settle`），並補 manager 層回歸測試。

- **V053-decd40e-3 [High]** [crates/sw-core/src/session_manager.rs:3006](file://crates/sw-core/src/session_manager.rs#L3006-L3011) 與 [crates/sw-core/src/session_manager.rs:4272-4277](file://crates/sw-core/src/session_manager.rs#L4272-L4277) — `00df9898` 在 `spawn_attach_with` 的 `is_open_blocked` 分支新增 `custody_owner_attached_locked` 通知 actor，使 fallback session 的 W6 外部 attach 在改指期間即送出 `DeviceAttached(新路徑)` 把 `attach_seen_during_open_stop` 設為 `true`（導致 `rebound_absorb_attach = false`）；但 `reattach_existing:4275` 於 `serial.open_exclusive(舊路徑)` 回 `Err(_)` 後未檢查 `still_valid` 即無條件再呼叫 `self.send_attached(by_id)`，引入 **issue 384（BC-40 第 4 點）退步**。
  - **具體失敗情境**：
    1. `DETACHED` fallback session 在 `RIG_OLD` 啟動 W6 `reattach_existing`（已 `BeginExternalAttach(T1)` 並登記帳本 `Opening(T1)`，停在 `serial.open_exclusive(RIG_OLD)`）。
    2. 裝置改指為 `RIG_NEW`（`update_devices([(by_id, RIG_NEW)])`）：`op.cancel()`、`detach_by_id(Rebound)` 寫入 `custody(T1).cancel = Some(Device)` 並送 `DeviceDetached(Rebound)` 進 `pending_open_stop(Rebound)`；接著 `spawn_attach` 走 `L3006` 送 `DeviceAttached(RIG_NEW)` 給 actor，actor 設 `attach_seen_during_open_stop = true`。
    3. `serial.open_exclusive(RIG_OLD)` 回傳 `Err(OpenError::NotFound)`（舊節點因改指消失的正常 OS 結果）：`L4274` 呼叫 `abort_external_attach` 結算 `T1` 並送 `CustodyTerminal(T1, true)`，actor 收斂為 `DETACHED`＋`DEVICE_REBOUND_REQUIRED` 且 `rebound_absorb_attach = false`；緊接著 `L4275` 無條件執行 `self.send_attached(by_id)` 送出第二次 `DeviceAttached(RIG_NEW)`。
    4. **預期**（issue 384／BC-40）：收斂在 `DETACHED`＋`DEVICE_REBOUND_REQUIRED`，`open_attempts(RIG_NEW) == 0`，不自動開新路徑（`00df9898` 之前因 `attach_seen == false`，`rebound_absorb_attach = true` 會吸收該通知）。**實際**：actor 收到第二次 `DeviceAttached(RIG_NEW)` 後立即發 `Effect::OpenBridge(RIG_NEW)` 自動開啟新路徑。（同理在拔除→插回 `RIG_NEW` 且 `open_exclusive(RIG_OLD)` 回 `NotFound` 時，`L4275` 亦會繞過 W6 再偵測直接以 `DeviceAttached` 開埠並與 `finish_worker_op_and_respawn` 競態。）
  - **確切修法**：將 [crates/sw-core/src/session_manager.rs:4275](file://crates/sw-core/src/session_manager.rs#L4275) 改為僅在 `self.still_valid(by_id, &real, op)` 為真時才呼叫 `self.send_attached(by_id)`（已因改指、拔除、release 或 shutdown 取消的作業不再補送 `DeviceAttached`；拔除重插改由既有 `op.respawn` 在 `finish_worker_op_and_respawn` 統一接回），並於 `v053_single_handle.rs` 補上 `External × Opening × Retarget` 時 `open_exclusive(RIG_OLD)` 回 `NotFound` 的測試。

- **V053-decd40e-4 [Medium]** [crates/sw-core/src/session_manager.rs:3700-3702](file://crates/sw-core/src/session_manager.rs#L3700-L3702) 與 [crates/sw-core/src/session_manager.rs:4221](file://crates/sw-core/src/session_manager.rs#L4221) — `4fc4c77e` 以單調設為 `true` 的 `op.external_accepted` 在 `finish_worker_op` 壓掉 `op.reattach_waiting`（`reattach_waiting && !external_accepted`）；當該次外部 attach 已先結束、而 `op` 尚未執行 `finish_worker_op` 移出 `inflight` 時，新到達的 `Effect::Reattach`（`after_clear = true`）會被舊的 `external_accepted == true` 錯誤吞掉。
  - **具體失敗情境**：
    1. fallback session 的 `reattach_existing`（`op1`）經 `begin_external_attach(T1)` 成功後設 `op1.external_accepted = true`（`L4221`），登記 `Opening(T1)` 於 `RIG_OLD`。
    2. 裝置改指至 `RIG_NEW`（`op1.cancelled = true`、`op1.device_gone = false`）；`op1` 於檢查點呼叫 `abort_external_attach` 結算 `T1` 並送 `CustodyTerminal(T1, true)`，接著停在 `finish_worker_op` 之前（`op1` 仍在 `inner.inflight`）。（另一等價路徑：`op1` 送出 `CustodyOffer(T1)` 後停在 `finish_worker_op` 前，actor 接手後立即被 `session.clear` 排空並送出 `Effect::Reattach`。）
    3. actor 處理 `CustodyTerminal(T1, true)` 收斂為 `DETACHED`＋`DEVICE_REBOUND_REQUIRED`；操作者接著呼叫 `session.clear`，`request_reattach` 設 `state = ATTACHING`、`reattach_pending = true` 並發 `Effect::Reattach`。
    4. `spawn_attach_with(after_clear = true)` 命中 `inner.inflight` 中的 `op1`，設 `op1.after_clear = true`、`op1.reattach_waiting = true`；因 `op1.device_gone == false`，`op1.respawn` 維持 `false`。
    5. `op1` 執行 `finish_worker_op`：`respawn = false || (true && !true) = false`，直接移出 `inflight` 結束。
    6. **預期**：`op1` 收尾後重新 `spawn_attach_with(after_clear = true)` 完成 `clear` 的重新 attach。**實際**：`Effect::Reattach` 遺失，session 永久停在 `ATTACHING`（`reattach_pending = true`）且 0 handle、0 worker。
  - **確切修法**：移除 `AttachOp::external_accepted` 欄位（及 `L3702` 的 `&& !op.external_accepted.load(Ordering::SeqCst)`），改在 [crates/sw-core/src/session_manager.rs:4221](file://crates/sw-core/src/session_manager.rs#L4221)（`begin_external_attach` 回 `true` 之後）立即執行 `op.reattach_waiting.store(false, Ordering::SeqCst)`。如此在受理前到達的 `reattach_waiting` 由本次外部 attach 消耗，而在外部 attach 受理並結束之後新到達的 `reattach_waiting` 於 `finish_worker_op` 仍會重起作業。

## 既有碼待辦（不計入結論）

- **待登記節點與釘值測試（依審查清單第 0 項，由編排者整合時一次處理）**：
  - `crates/sw-core/tests/v053_single_handle.rs` 8 個新節點（待補進 `contracts/coverage_map.yaml` 與 L1 必要集合鎖）：
    - `v053_single_handle_open_in_flight_matrix`
    - `v053_single_handle_removed_open_failures_converge`
    - `v053_single_handle_event_sequences`
    - `v053_single_handle_released_attach_in_flight`
    - `v053_detached_removal_records_device_removed_unless_terminal`
    - `v053_single_handle_manager_matrix`
    - `v053_single_handle_replug_during_worker_finish`
    - `v053_single_handle_replug_yields_to_stop`
  - 3 支釘住 BC 編號與 universe 數量的既有契約測試（因 BC-40～42 尚未於整合階段登記）：`tests/test_contracts_catalog.py::test_bc_real_five_bcs_registered`、`tests/test_rust_contract_coverage.py::test_od99_real_universe_has_adjudicated_l1_or_python_nodes`、`tests/test_rust_contract_coverage.py::test_stage2_contract_ids_have_locked_rust_coverage_not_stage1_python`。
- **SPEC-GAP 1、2 待編排者正式裁決**：
  - `RELEASED` 上 `device.attach` 開埠在途時拔除維持 `RELEASED`（採 Python 語意，對照 O2 字面）。
  - O2 與 O4 重疊（`DETACHED` 帶終局錯誤且開埠在途時拔除）：`ad9b8771`／`decd40e0` 採「落盤成功已生效 → 清除原錯誤並寫 `DEVICE_REMOVED`／`DEVICE_NOT_FOUND`；attach 尚未生效 → 依 O4 保留終局錯誤」，與 Python `_detach_session_locked` 一律寫 `DEVICE_REMOVED` 不同。
- **既有碼觀察（非開埠在途路徑）**：
  - `READY` 一般拔除排空期間（`StopOp::from_open == false`）裝置插回時，`DeviceAttached` 在 `RECOVERING` 被直接忽略（[session_core.rs:4820](file://crates/sw-core/src/session_core.rs#L4820)、[L8152](file://crates/sw-core/src/session_core.rs#L8152)），與實作者回報所述一致。
  - [session_core.rs:4408](file://crates/sw-core/src/session_core.rs#L4408)（`attach_request` 的 `session_attach` 在途分流）：當僅因 `!retired_drains.is_empty()` 進入 `attach_inflight`（`open_in_flight() == false` 且 `reopen_after_retired == false`、`reattach_after_settle == false`）時，把 `state` 改為 `ATTACHING` 但未標記重開，若 `WorkerStopped` 前不再有裝置事件會停在 `ATTACHING`。

## 對裁決的異議（不計入結論）

無

結論：需修正
