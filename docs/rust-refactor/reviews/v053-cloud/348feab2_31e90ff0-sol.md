> 審查者：claude-fable-5-2（codex 額度用完期間代理，2026-12-24 編排者依額度調派）

# 增量審查報告：fix/v053-single-handle（348feab2..31e90ff0，22 個 commit）

審查者：claude-fable-5-2（代理）。工作樹未修改（`git status` 乾淨，HEAD 31e90ff0）。

## A 前輪 finding 核對

無（本次沒有前輪報告）。

## B 新發現

### 清單逐點結果

**0. 登記**：不在本項範圍，未列 finding。

**1. 窮舉的範圍**

沒有涵蓋、而且會藏缺陷的三項（各對應一項 finding）：

- 兩支窮舉只判 Q1～Q7，不判 session 的欄位內容。`released_by`／`released_at` 殘留不會被抓到（V053-31e90ff-1）。
- manager 層的時點全由測試鉤子決定，背景開埠工作與 RPC 執行緒之間的排程先後不在列舉內（V053-31e90ff-2）。
- 兩支都只有一塊板、一個 session，跨板的交錯不涵蓋（V053-31e90ff-3 的窗口）。

其餘沒有涵蓋的項目與設計文件 7.3 一致，我沒有找到具體失敗情境：

- 登入失敗、reboot recovery、self-test、console、互動 lease、FLASHING。
- 兩個 `update_devices` 重疊（有 `pump_lock`）。
- 計時器只推進固定 4 秒。
- 深度上限 actor 3、manager 2。

「它應該抓得到的順序」我用兩種方式確認：

- **突變後由窮舉回報**：在暫存複本各拿掉一段修正，窮舉回報的最短順序見下表 8 條，全部抓得到。順序是窮舉找出來的，不是我手寫的。
- **我手寫的兩條探針順序**：窮舉都抓不到，分別成為 V053-31e90ff-1 與 -2。
  - `(Released) → DeviceAttach, Open(0,Other), Replug, Commit(0,true)`：欄位殘留，檢查器不看欄位。
  - 佔位退休落盤失敗 × 改綁 × release，且開埠工作晚於交接關閉：排程先後不在列舉內。

| 拿掉的修正 | 窮舉抓到的最短順序 | 違反 |
|---|---|---|
| `converge` 步驟 1 | `(External,在線) → Unplug, W6(true)` | Q1、Q4、Q5 |
| `converge` 步驟 2 | `(DetachedOnline) → Clear, Clear, Recover` | Q3 兩個 handle |
| `converge` 步驟 3 | `(DetachedOnline) → Bind, Replug, Bind` | Q2 |
| `converge` 步驟 5 Direct | `(External,在線) → Recover, W6(false)` | Q1、Q4、Q5 |
| decd40e-1 | `(SessionAttach) → Shutdown, Open(0,Cancelled)` | Q2 回覆 0 次 |
| BC-45 `removed_drain` | `(Ready) → Replug, Drain(0,true)` | Q5 |
| decd40e-2 | `(SessionAttach…) → Retarget, Clear, Manager(0)` | Q1、Q4、Q5 |
| `closed_ok` 過濾 | manager：改指、停在關閉途中 × clear | Q5 重開兩次 |

**2. 檢查器本身**

方法：`git archive 31e90ff0` 複本加環境變數開關，獨立 target，一次一個 test binary。不開任何開關時 `v053_convergence`、`v053_single_handle` 全綠。

| 突變 | actor 窮舉 | manager 窮舉 | 具名回歸 |
|---|---|---|---|
| M1～M7：`converge` 步驟 1、2（兩個分支）、3、4、5（Reattach、Direct）各拿掉一個 | 全紅 | 未跑 | M5：`v053_bind_timeout_*` 4 支紅 |
| M8 decd40e-1 | 紅（15 類） | 紅 | `v053_decd40e_1_…` 紅 |
| M9 BC-45 | 紅 | 紅 | — |
| M10 decd40e-2 | 紅 | 綠 | `v053_decd40e_2_…` 紅 |
| M11 已知未修 B | 紅 | 紅 | — |
| M12 decd40e-3 | — | 紅 | `v053_decd40e_3_…` 紅 |
| M13 decd40e-4 | — | 紅 | 3 支紅 |
| M14 `close_parked_for_bind` 不結算等待 | — | 紅 | 1 支紅 |
| M15 `closed_ok` 過濾 | — | 紅 | 1 支紅 |
| **M16 `opening_at` 過濾** | — | **綠（深度 2 與 3）** | **全綠** |
| M17 `attach_absorbed_by_open` | — | 綠 | 1 支紅 |
| M18 `reattach_existing` 取消早退 | — | 綠 | 1 支紅 |
| M19 Q7 token 比對（`owns_record`） | — | 紅 | 2 支紅 |
| M20 交接 offer | — | 綠（`close_unclaimed_handoff` 仍收尾） | 1 支紅 |
| M21、M22 manager clear 的兩個分支 | — | 紅 | — |

- Q1～Q5 都有對應的突變轉紅。
- Q7 由 M19 轉紅。
- Q6 由 M12、M18 的具名回歸與 M21 轉紅。
- 唯一全綠的是 M16（V053-31e90ff-3）。

沒有以突變驗證的具名回歸：

- `v053_bind_commit_failure_after_replug_reattaches`
- `v053_session_attach_takes_over_parked_handle_after_bind_failure`
- 兩支 `*_placeholder_retire_failure_*`（實作者說以拿掉交接處理取得紅燈，我沒有重做）

**3. 例外、放寬、縮小深度**

- **深度與事件集沒有縮小**：`MAX_DEPTH`、`MAX_EXTERNAL`、16 個外部事件、manager 預設深度 2，與紅燈基準 348feab2 相同。
- **檢查器的例外都對得上 SPEC-GAPS**：

| 例外 | 對應 |
|---|---|
| 關閉未確認時豁免 Q1、Q4、Q5；shutdown 等待者可不回覆、但不得 `ok:true` | SPEC-GAP 3（DR-4(b)） |
| clear 時在途的開埠若失敗，可再補一次 | SPEC-GAP 5 |
| 被拒絕的 clear／attach／release 還原 Q5、Q6 簿記 | 模型修正；被拒的操作本來就不該改變期望 |
| 改指後兩種結果都接受 | SPEC-GAP 8、9 |
| manager「恰好一次」多放一次 | SPEC-GAP 11；M15 證明寬限沒有蓋住 `closed_ok` 那一格 |

- **模型改動都附產品碼出處**，我逐項讀過，沒有發現藉此避開違反：
  - `Missing` 拆成兩步、release 只在沒有停止待決時取消開埠：這兩項讓交錯變多。
  - bind 只取消被交出的那一筆、W6 在途時 manager 的插回作業延後：與 `route_after_release_settle`、作業表的去重一致。
- **`i264_half_line.rs` 兩支改寫（SPEC-GAP 1）**：三項原斷言都保留，只把關閉次數的檢查移到 `READY` 之後。我判定沒有削弱，是否追認由編排者決定。

**4. issue 384、300、281、412、420**

對應測試全綠，沒有看到退步：

- issue 384：`i384_rebound_convergence` 5 passed。
- issue 300：`reattach_retry_i300` 16 passed、`reattach_retry_rpc` 4 passed。
- issue 281：`dispatch` 248 passed。
- issue 412、420：`i420_yaml_target_authority` 78、`i420_device_declaration` 8、`i420_yaml_target_authority_rpc` 4 passed。

`i420_yaml_target_authority.rs` 只有三處 `last_error` 預期改成 `DEVICE_REMOVED`，在 brief 第 5 步核准的範圍內。

**5. 驗收第 3、4、5 項實跑**

命令式：`light-slot cargo test --locked -p <crate> --features test-fakes --test <名稱>`，HEAD 31e90ff0。

| 測試 | 最後一行 |
|---|---|
| sw-core `v053_convergence` | `ok. 1 passed; 0 failed`（45.90 s） |
| sw-core `v053_single_handle` | **首輪 `FAILED. 31 passed; 1 failed`**；另重跑 8 次，7 綠 1 紅 |
| sw-core `i384_rebound_convergence` | 5 passed |
| sw-core `i420_yaml_target_authority`／`i420_device_declaration` | 78 passed／8 passed |
| sw-core `i264_half_line` | 42 passed |
| sw-core `session_manager`／`session_core`／`custody` | 152／90／76 passed |
| sw-core `drain_release`／`drain_release_e2e`／`reattach_retry_i300` | 221／15／16 passed |
| sw-core `command_exec`／`daemon_log` | 564／33 passed |
| sw-daemon `dispatch` | 248 passed、1 ignored |
| sw-daemon `reattach_retry_rpc`／`i420_yaml_target_authority_rpc`／`daemon_log` | 4／4／23 passed |
| sw-daemon `event_lifecycle` | 首輪 `FAILED. 3 passed; 1 failed`；整支再跑 2 次皆 4 passed |

整包 sw-core：

- 命令：`heavy-slot serialwrap-v053 nice -n 10 cargo test --locked -p sw-core --features test-fakes --no-fail-fast`
- 結果：rc=101，合計 3116 passed、1 failed、1 ignored。
- 紅的仍是 `v053_release_during_placeholder_retire_failure_converges`。
- 實作者回報的「3117 passed、0 failed」我沒有重現。

靜態檢查皆 rc=0：

- `cargo check --locked --target x86_64-pc-windows-gnu -p sw-core -p sw-daemon --all-features`
- `python3 -m policy_check --repo .`
- `python3 -m tools.contracts check`（`"findings":[],"ok":true`）
- `python3 scripts/rust/check_cfg_boundary.py`

其他說明：

- 本次 diff 沒有 Python 測試檔。
- 實作者另外回報的 Windows `cargo check --workspace`、`regen_lock.py --check` 與三支釘值 pytest 不在驗收第 3～5 項內（後兩者屬清單第 0 點的登記）。我沒有實跑，也不據以下結論。
- 實測總時間遠超過一般規則的 15 分鐘，原因是清單第 2、5 點要求的突變與驗收。
- 證據留在 `~/.cache/serialwrap-cargo/solrev-v053-v053-single-handle-target/review-notes/`（1.6 MB）。
- 暫存複本與我建立的 TMPDIR 已刪。同目錄下原本就有的 `copy-target` 被我拿來建複本，現為 554 MB，沒有刪。

### Finding

**V053-31e90ff-1 [High]** `crates/sw-core/src/session_core.rs:3484-3510`（`attach_failed_committed`，45b25f4c 引入）— 落盤回條到達時 session 已被別的事件接手（`moved_on`），就連 `released_by`／`released_at`／`released_reason` 也不清。

- **失敗情境**：`RELEASED` → `device.attach` → 開埠失敗（非 NotFound）→ unreleased 落盤回條前裝置拔插並重新接上 → 落盤成功。
- **預期**：`READY`，`released_by`、`released_at` 為 null。Python `attach_device`（`origin/main:sw_core/session_manager.py:3528-3560`）在開埠失敗當下就清；348feab2 也是無條件清。
- **實際**：`state=READY released_by=Some("cli") released_at=Some(…)`。這是複本探針把 actor 層 `[DeviceAttach, Open(0,Other), Replug, Commit(0,true)]` 推到靜止的結果。落盤失敗的分支同樣只在 `!moved_on` 時才清（靜態讀碼，探針只跑了落盤成功）。
- **嚴重度依據**：公開欄位與 Python 不同，而且是本輪引入的退步。
- **影響範圍**：有限。只出現在 session 的公開欄位，不寫進 state.json，下一次 release 會覆寫。窗口是落盤回條之前的另一個事件（拔插、別的用戶端的 attach 或 clear）。
- **修法**：
  - `moved_on` 只用來擋 `set_state(Detached)`。
  - released 三個欄位改在 `attach_open_failed` 失敗當下清除（與 Python 相同）；或在回條時只有「新的 release 已接手」（`state == Released`、Release 停止待決、新的 `release_persist_pending`）才保留。
  - 補一支具名回歸，並讓窮舉在靜止時檢查「非 `RELEASED` 的 session 不得帶 `released_by`」。

**V053-31e90ff-2 [Medium]** `crates/sw-core/tests/v053_single_handle.rs:3032-3072`（`v053_release_during_placeholder_retire_failure_converges`，4ca35cbe 新增）— 結尾 `assert_eq!((open_count, close_count), (1, 1))` 取決於排程，不決定。

- **實測**：整支 9 次 2 紅，整包 1 次再紅，都是 `left: (2, 2) right: (1, 1)`；單獨跑這一支 25 次全綠。
- **成因**：bind 成功後 manager 送出的開埠工作，若晚於交接 handle 關閉才登記，就會真的開一次，再因 release 取消而關閉。測試沒有固定這個先後。在複本的 `register_plain_open` 前加 600 ms 延遲，4 次全紅。
- **產品行為沒有違反規則**：事件序是 `open, close, open, close`，兩個 handle 沒有重疊；release 回覆時裝置已關閉、狀態 `RELEASED`。同族另兩支 `placeholder` 測試在延遲下仍綠。
- **違反的規定**：裁決「測試的決定性」第 1 點與 T4；驗收第 3 項也因此無法穩定通過。
- **修法**：
  - 放行退休收尾之前，先以明確事件等 bind 引發的開埠工作結算（背景工作歸零、沒有在途作業），再斷言 `(1, 1)`。
  - 另補一格把「開埠晚於交接關閉」固定下來，斷言 `(2, 2)` 且事件序不重疊。
  - 不得放寬成 `<= 2`。

**V053-31e90ff-3 [Medium]** `crates/sw-core/src/session_manager.rs:3271`（`update_devices` 的 `!inner.opening_at(k, &n.real_path)`，5824124e 引入）— 拿掉這個條件後沒有任何測試轉紅。

- **實測（M16）**：把該行改成 `&& (開關 || !inner.opening_at(k, &n.real_path))`，開關打開即略過這個條件。`v053_single_handle` 33 passed；`SW_V053_MGR_DEPTH=3` 的 manager 窮舉（3,571 格）也綠。
- **原因**：它的具名回歸 `v053_clear_during_retarget_close_keeps_current_path_open`（`v053_single_handle.rs:3150`）在 03406700 加入 `closed_ok` 過濾後，單靠 `closed_ok` 就會過。屬「回歸測試在沒有修正時不會紅」。
- **仍需要它的情境**（靜態推得，沒有實跑）：兩塊板。A 的預開 handle 關閉卡住 `update_devices`，同一份快照裡 B 改指；卡住期間 B 的 clear 已用新路徑登記開埠。B 不在 `closed_ok`，只有 `opening_at` 擋得住那次 Rebound 取消。兩支窮舉都只有一塊板。
- **修法二選一**：
  - 補一支兩塊板、以暫停點固定順序的具名回歸，拿掉 `opening_at` 時為紅。
  - 確認不可達後刪除，並比照 SPEC-GAP 10 登記為防禦。

**V053-31e90ff-4 [Low]** `crates/sw-core/src/session_manager.rs:9404-9407`（`bind` 補排 `spawn_attach_with(&old_by_id, …)`）— 改綁成功後舊板已不屬於任何 session，卻走會結束名稱穩定等待的手動路徑。

- **觀察**：`spawn_attach_with` 開頭就 `end_name_wait`；自動路徑 `spawn_attach` 才會略過等待中的裝置。有離線的宣告 target 時，舊板可能不經 H1 的等待就進動態偵測。
- **證據程度**：靜態觀察，沒有實跑，也沒有構造出失敗輸出。
- **修法**：改綁成功的分支改呼叫 `spawn_attach`。

## 既有碼待辦（不計入結論）

- sw-daemon `event_lifecycle::shutdown_aborts_long_handler_within_budget`（`event_lifecycle.rs:197`）整支 3 次 1 紅（「aborted handler 已回收」left Some(1)、right Some(0)）。本輪 diff 沒有動 sw-daemon，也沒有動事件分派的檔案（sw-core 只改 `session_core.rs`、`session_manager.rs`、`actor.rs`、`mailbox.rs`），所以沒有歸到本輪。我沒有在基準 commit 上重現。
- 實作者自列：沒有預開 handle 而改綁落盤失敗後，`session.attach` 仍可能回 `DEVICE_NOT_FOUND`。

## 對裁決的異議（不計入結論）

無。

結論：需修正
