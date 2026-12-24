> 審查者：claude-fable-5-2（codex 額度用完期間代理，2026-12-24 編排者依額度調派）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-18d962e-1 | High | 已修 `66a1babf` | 0 | 沒有退步。同次掃描的別名仍回宣告的 target，Y12 各格在 `i420_yaml_target_authority` 通過。 |
| V053-18d962e-2 | Medium | 已修 `66a1babf` | 0 | 沒有退步。Y9 的原始 bindings 判定本輪未動。 |
| V053-18d962e-3 | Medium | 依裁決不處理 | 3 | L1 與 coverage 登記由編排者整合時處理（清單第 0 點），清單見「既有碼待辦」。 |
| V053-a315d74-1 | High | 依裁決不處理 | 0 | 原修正 `546e4c83` 的在線交接已在 `9c504de0` 移除。原情境現在是 H5 的核准限制：不交接，只記一筆 WARNING。 |
| V053-a315d74-2 | Medium | 已修 `08ec5815` | 0 | 沒有退步，Y7 延到初次掃描的測試通過。 |
| V053-f25ba68-1 | High | 已修 `9c504de0`＋`c163b898` | 0 | `SessionSettled` 與 `legacy_rebind_retry` 整組移除，改為每次掃描由 `scan_completed` 補排，原「重試遺失」情境不存在。但取代它的補排條件有新缺陷，見 B 的 V053-3d126be-1。 |
| V053-f25ba68-2 | High | 已修 `c163b898` | 0 | `bind` 新增別名衝突檢查（`crates/sw-core/src/session_manager.rs:9201-9221`）。`i420_h7_alias_bind_to_board_held_by_other_session_is_already_bound` 通過：兩個名稱都回 `DEVICE_ALREADY_BOUND`，COM1 的開關次數與 state.json 不變。 |

## B 新發現

審查 HEAD `3d126be8`，範圍 `f25ba68d..3d126be8` 共 10 個 commit，沒有 merge commit。工作樹結束時乾淨。

**V053-3d126be-1 [High] `crates/sw-core/src/session_manager.rs:3004-3020`（`scan_completed` 的 H6 補排，`c163b898` 引入）— 補排條件沒有確認「override 與宣告值是同一塊板」，每次掃描都對宣告名稱的板子重新開埠並送探測**

條件只看四件事：sid 在 `legacy_overrides`、目前 `device_by_id` 不等於宣告值、裝置表有宣告值這個鍵、沒有 session 使用該鍵。`legacy_overrides` 收的是所有 Y7 override（`:5715`），包含指向另一塊板的。`legacy_alias_target`（`:3555-3570`）有「該板名稱集合含 override」這個條件，這裡漏了。

具體輸入：
- YAML 只有非 passthrough 模板；`COM0` 宣告 `/s/by-id/usb-A`。
- state.json 的 binding `t:COM0 → /s/by-id/usb-B`，是另一塊板（Y7，0.5.2 留下的占用）。
- 宣告的 A 板在線，但偵測不到任何模板（不回應，或停在 bootloader）。

預期（BC-12、Python）：板子出現時開埠並送一次探測換行，沒有 session；之後名稱集合不變的掃描不再開埠、零 TX。

實際（探針 3）：5 次內容不變的掃描後，A 板的 `(open_count, write_calls)` 由 `(1, 1)` 變成 `(6, 6)`。產品上 watcher 每秒一輪，等於沒有 session 的板子被持續送空 Enter；U-Boot 的空 Enter 會重複上一個命令。

同一缺陷的第二個形態（探針 1）：模板齊全但 `max_sessions: 1` 已滿時，「已達 max_sessions=1，忽略裝置 /s/by-id/usb-A」由 1 筆變 6 筆，另多起 5 個 attach worker。Y8 規定只警告一次。

探針 2 已排除一種情況：有 passthrough 模板而開埠失敗時，會建立 fallback session，補排不再觸發。

**確切修法：**補排條件加上與 `legacy_alias_target` 相同的同板判斷（`inner.devices[declared]` 的 `device_names` 含該 target 目前的 `device_by_id`）。補兩支回歸測試（override 指向另一塊板；一支 session 已滿、一支無 passthrough 且偵測不到），斷言 N 次不變的掃描後 WARNING 數、`open_count`、`write_calls` 都不變。

**V053-3d126be-2 [Low] `session_manager.rs:3426-3451`（`idle_claimants`）** — 「沒有排空中的舊 bridge」是由 actor 回報的 `DETACHED` 推得。state 只是登記檢查之外的附加必要條件，不違反特別審查 B，我也構不出「DETACHED、登記全空、舊 handle 仍在關閉、裝置在線」的情境。fence 已有 `retired_drains_pending`（`session_core.rs:6064-6069`）可直接判斷，建議改用。

**V053-3d126be-3 [Low] `crates/sw-core/tests/i420_yaml_target_authority.rs` 的 `i420_h6_replug_while_old_bridge_closes_still_attaches`** — `wait_until` 內含 `sleep(50ms)` 後重送掃描，與 BC-34 契約文字「H 系列不用實時」不一致。建議改等關閉回條事件後送一次掃描。

**V053-3d126be-4 [Low] `session_manager.rs:3324-3378`（`late_alias_warnings_locked`）** — WARNING 寫「宣告的 {declared}」，取的是 target 目前的 `device_by_id`；target 帶 override 時印出的是 override，不是 YAML 原始宣告值。

### 清單逐點

1. **H8**：除上述 High 之外，沒有找到會停止在線 session 的自動路徑。
   - 黏著規則只在認領者真的沒有 handle 時才改名（`:3410-3424`、`:3497-3509`）。
   - worker 登記早於帳本移除（`:7895-7896`），沒有空窗。
   - 改名後舊名稱的開埠會被 `register_plain_open` 擋下（`:6052`）。
   - `reattach_existing` 與 `normalize_legacy_override` 只對 `DETACHED` 或 clear 收尾的 `ATTACHING` 送 `Bind`（`:4967`、`:3580`）。
   - watcher 的 Delta、Tick 與 bind 的重新命名都在 `pump_lock` 內（`:8477-8480`、`:9378`）；公開的 `update_devices` 不在鎖內，daemon 只在 watcher 啟動前呼叫（`daemon_main.rs:1436-1440`）。
2. **H1、H3、H4**：沒有找到遺失裝置或永久等待。
   - watcher 每輪固定「Delta（有變更時）→ Tick」，掃描失敗只送 `ScanFailed`（`device_watcher.rs:130-172`）。
   - 等待以實體路徑為鍵，裝置消失即丟棄，3 秒上限在每次掃描完成時檢查（`:2973-3030`、`:3262-3310`）。
   - 手動開埠在登記的同一臨界區結束等待，失敗即恢復（`:6103`、`:6119`、`:6218-6222`）。
3. **既有行為與移除乾淨度**：Y1～Y12、帳密隔離的測試全過；既有測試的改動只是多送一次掃描，斷言沒有削弱。`git grep` 對交接相關識別字沒有殘留，只剩 BC-34 說明「已移除」的文字。刪除的 9 支都是只測交接的 `i420_y12a_late_*`／`i420_y12d_late_alias_*`。回滾：`state_store.rs` 本輪未動，未實際啟動 0.5.2 讀回。
4. **H5**：只在動態 session 真的持有（`Sticky`）時發出，文字含目前 COM、宣告的 COM 與「拔插或重啟 daemon 後會回到宣告的 COM」，同一組只記一次。除上面的 Low 外沒有問題。
5. **實跑**：見下表。

**特別審查 A**：`finish_worker_op`（`:4489-4527`）的修正成立。帶 worker 自己 token 的 `Opening` 只有 W6 一種形狀（`:5034-5058`），其餘登記點立即轉 `Held`／`Taken`，沒有紀錄靠舊的無條件移除收尾。在 `640c2a7f`（只有測試、沒有修正）跑同一檔是 `70 passed; 6 failed`，失敗的含 `i420_worker_finish_keeps_open_registered_by_session` 與 5 支 H8／H9；HEAD 全綠，回歸測試有效。另兩處不比對 token 的移除見「既有碼待辦」。

### 實跑結果

原本排 heavy-slot，排隊約 7 分鐘仍未輪到，改走 light-slot 分段依序執行。共同環境：`CARGO_TARGET_DIR` 為指定目錄、`CARGO_INCREMENTAL=0`、PATH 去掉 `/mnt/*`。log 都有工作樹路徑的 `Compiling`。本輪沒有新增或修改 Python 測試檔，未跑 pytest。

| 命令（省略 `light-slot` 前綴） | 最後結果行 |
|---|---|
| `cargo test --locked -p sw-core --features test-fakes --test i420_device_declaration --test i420_yaml_target_authority --test session_manager -- --quiet` | 三支分別 8／76／152 passed；`test result: ok. 152 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.64s` |
| `… -p sw-core … --test session_core --test custody -- --quiet` | 76（custody）／90 passed；`test result: ok. 90 passed; 0 failed; …; finished in 0.42s` |
| `… -p sw-core … --test drain_release --test drain_release_e2e -- --quiet` | 221／15 passed；`test result: ok. 15 passed; 0 failed; …; finished in 3.26s` |
| `cargo test --locked -p sw-pal --features test-fakes --test device_source -- --quiet` | `test result: ok. 30 passed; 0 failed; …; finished in 2.31s` |
| `cargo test --locked -p sw-daemon --all-features --test i420_yaml_target_authority_rpc --test dispatch --test event_lifecycle -- --quiet` | 242（1 ignored）／4／4 passed；`test result: ok. 4 passed; 0 failed; …; finished in 1.24s` |
| `cargo check --locked --target x86_64-pc-windows-gnu -p sw-core -p sw-daemon --all-features` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 5.21s`` |
| `python3 -m tools.contracts check`（直接執行） | `"findings":[],"ok":true` |
| `python3 -m policy_check --repo .`（直接執行） | `133 code(s) across 2 namespace(s) documented.`；25 pass、0 fail、2 warn（R-19、R-22），沒有 PR context |

以上 rc 皆為 0。Windows 只有交叉編譯。

探針在 `3d126be8` 的 `git archive` 副本加三支測試後執行（`-- reviewer_ --test-threads=1 --nocapture`，log 有副本路徑的 `Compiling`）：`test result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 76 filtered out`，rc=101。探針原始碼與 log 在 `<CARGO_TARGET_DIR>/review-r3/` 的 `reviewer-probes.rs.txt`、`probe3.log`、`red.log`。

副本與工作樹共用同一組建置產物，所以兩份副本都已刪除，並對 `sw-core`、`sw-pal`、`sw-proto` 做了 `cargo clean -p`；下一輪會由工作樹重新編譯。

## 既有碼待辦（不計入結論）

- 待登記（L1 鎖、`coverage_map`、三支釘值測試）：
  - 新增 35 支，都在 `crates/sw-core/tests/i420_yaml_target_authority.rs`：`i420_h1_*` 9 支、`i420_h2_*` 2、`i420_h3_*` 1、`i420_h4_*` 2、`i420_h5_*` 3、`i420_h6_*` 6、`i420_h7_*` 1、`i420_h8_*` 5、`i420_h9_*` 5、`i420_worker_finish_keeps_open_registered_by_session`。
  - 刪除 9 支：`i420_y12a_late_alias_handoff_{blocked_when_old_close_fails, cancelled_when_board_removed, waits_for_inflight_open, waits_for_old_bridge_close}`、`i420_y12a_late_by_path_link_moves_board_to_declared_com`、`i420_y12d_late_alias_{normalizes_legacy_override_online, old_close_fails_keeps_override_and_warns, rebinds_after_inflight_open_stop_finishes, rebinds_after_old_bridge_stop_finishes}`。
  - `sw-core` lib 的 `device_hold::tests` 5 支隨模組刪除。
- `update_devices` 的未消費預開作業（`session_manager.rs:3129-3135`）與 `close_parked_for_bind`（`:9415-9418`）仍不比對 token 就移除 `Opening`。同一 by_id 只有一筆紀錄，parked 作業的紀錄正常是 `Held`，本輪沒有讓它變得可達；建議比照 `finish_worker_op` 加上 token 比對。
- H7 的衝突檢查之前，`bind` 仍會先取消本 session 舊 by_id 的在途作業（`:9156-9183`）。這是既有順序，指定正式名稱時相同。
- policy 的 R-19、R-22 仍為 warn，不在本輪範圍。

## 對裁決的異議（不計入結論）

無。

結論：需修正
