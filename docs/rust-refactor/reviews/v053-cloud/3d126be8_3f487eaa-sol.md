> 審查者：agy gemini-4-neon-xhigh（codex 額度用完期間代理，2026-12-24 編排者依額度調派）

> 審查者：agy gemini-4-neon-xhigh（非實作者審查者；工作樹乾淨，未修改任何檔案）
> 審查範圍：`3d126be8..3f487eaa`（`5a68a6fd`、`3f487eaa` 共 2 個 commit，無 merge commit）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-18d962e-1 | High | 已修 `66a1babf` | 0 | 本輪未動，無退步。 |
| V053-18d962e-2 | Medium | 已修 `66a1babf` | 0 | 本輪未動，無退步。 |
| V053-18d962e-3 | Medium | 依裁決不處理 | 3 | L1 鎖、coverage 登記與三支釘值測試由編排者整合時處理；本輪新增 2 支測試併列於「既有碼待辦」。 |
| V053-a315d74-1 | High | 依裁決不處理 | 0 | 原在線交接已於 `9c504de0` 移除，維持 H5 核准限制。 |
| V053-a315d74-2 | Medium | 已修 `08ec5815` | 0 | 本輪未動，無退步。 |
| V053-f25ba68-1 | High | 已修 `9c504de0`＋`c163b898` | 0 | 本輪未動，無退步；其取代實作的補排缺陷（`V053-3d126be-1`）於本輪修正。 |
| V053-f25ba68-2 | High | 已修 `c163b898` | 0 | 本輪未動，無退步。 |
| V053-3d126be-1 | High | 已修 `3f487eaa`（測試 `5a68a6fd`） | 0 | [session_manager.rs](file://crates/sw-core/src/session_manager.rs#L3013-L3022) 的 H6 補排補上 `device_names(info).contains(&e.profile.device_by_id.as_str())`，與 [legacy_alias_target](file://crates/sw-core/src/session_manager.rs#L3558-L3572) 的同板條件完全對齊。兩支回歸測試在 `5a68a6fd`（無 `3f487eaa` 時每次 `unchanged_scan` 皆會重排 `A`）確實會紅，於 `3f487eaa` 皆通過。 |

（`V053-3d126be-2`～`V053-3d126be-4` 為 Low，依指示已列入待辦，不重複列。）

## B 新發現

NO FINDINGS

### 增量審查清單逐點確認

1. **V053-3d126be-1 兩種形態與延伸情境核對**（[session_manager.rs](file://crates/sw-core/src/session_manager.rs#L3003-L3032)）：
   - **形態一（無 passthrough 模板、未偵測板）與形態二（`max_sessions` 已滿）**：override 指向另一塊板 `B`、宣告板 `A` 在線時，`inner.devices.get(A)` 的 `device_names(info)` 不含 `B`，`scan_completed` 不再將 `A` 推入 `ready`；不重開埠、不再送 `\n`、不重複記 `max_sessions` 警告也不多起 worker。由 [i420_h6_override_to_other_board_does_not_reprobe_undetected_board](file://crates/sw-core/tests/i420_yaml_target_authority.rs#L1895-L1912) 與 [i420_h6_override_to_other_board_warns_max_sessions_once](file://crates/sw-core/tests/i420_yaml_target_authority.rs#L1915-L1937) 鎖定。
   - **override 指向離線板（或在線的另一塊板）**：不論 `B` 離線或在線，`A` 的 `DeviceInfo` 的 `device_names` 都不含 `B`，H6 補排條件為假；`A` 離線時 `inner.devices.get(A)` 為 `None` 亦為假。
   - **override 指向同板別名**：板子以 `A`（override）在線時 [device_key_locked](file://crates/sw-core/src/session_manager.rs#L3479-L3554) 依黏著規則維持鍵 `A`，`inner.devices.get(declared)` 為 `None`，不會在線上重開；板子拔插後以 `declared` 為鍵進入 `inner.devices` 時，`device_names(info)` 涵蓋 `by_id`、`aliases`、`real_path`（[session_manager.rs](file://crates/sw-core/src/session_manager.rs#L1295-L1306)），無論掃描主鍵是 `A` 還是 `declared` 都含 `e.profile.device_by_id`，改綁前正常補排，改綁完成後 [legacy_override_cleared](file://crates/sw-core/src/session_manager.rs#L3591-L3596) 移除 `legacy_overrides` 並更新 `e.profile.device_by_id` 即停止。
   - **released placeholder 與 RELEASED target**：`bootstrap_sessions`（[session_manager.rs](file://crates/sw-core/src/session_manager.rs#L5684-L5760)）只將 YAML target 加入 `legacy_overrides`，且 H6 迴圈有 `!e.released_placeholder` 守門；若同板已有 `released` 列，`device_key_locked`（`:3514-3516`）優先以 released 名稱命名，即使鍵剛好等於 `declared` 也會被 `session_by_id(declared).is_none()` 或 [spawn_attach_with](file://crates/sw-core/src/session_manager.rs#L3853-L3863) 的 `released.contains(by_id)` 在開埠與起 worker 前擋下。
   - **宣告板停在 bootloader**：override 指到另一塊板且無 passthrough 時，只在初次出現開埠並送一次探測換行，後續不變掃描零開埠、零 TX（不會反覆送空 Enter 觸發 U-Boot 重複執行上個命令）；若為同板 override，則於 target `DETACHED` 時照宣告值改綁一次並清除 `legacy_overrides`，後續由該 target 自身登入流程接手，不再觸發 H6 補排。
   - **target／設定有 passthrough 模板**：設定含 passthrough 模板且未滿 `max_sessions` 時，未偵測板於初次掃描即建立 `fallback` session（開埠失敗亦經 [record_dynamic_open_failure](file://crates/sw-core/src/session_manager.rs#L4759-L4790) 建 session），滿 `max_sessions` 時改由上述同板檢查擋下重複警告；若 YAML target 本身是 `platform: passthrough` 且以同板 override 停在 `ATTACHED` 靜默窗，`sticky` 仍保持 override 鍵而不重開埠。

2. **既有 H6 補排情境未退步**：
   - 同板 override 於舊 bridge 收尾期間帶著宣告名稱插回時，`device_key_locked`（[session_manager.rs](file://crates/sw-core/src/session_manager.rs#L3537-L3546)）把裝置表鍵改為 `declared`，其 `DeviceInfo` 仍保留原 `by_id`／`aliases`／`real_path`（含 `e.profile.device_by_id`）。因此 [scan_completed](file://crates/sw-core/src/session_manager.rs#L3013-L3022) 在舊 bridge 尚未 `DETACHED` 期間持續匹配（`normalize_legacy_override` 於 `:3584` 見非 `DETACHED` 直接返回，零開埠、零 TX），待 `DETACHED` 後於下一次掃描完成改綁並清除 override。實跑 `i420_h6_replug_while_old_bridge_closes_still_attaches` 與其餘 H6 案例全過。

3. **其餘每次掃描路徑查核**：
   - [DeviceWatcher::poll_once](file://crates/sw-pal/src/device_watcher.rs#L130-L172)：快照內容（`by_id`、`real_path`、排序後 `aliases`）不變時只送 `WatcherEvent::Tick`，不送 `Delta`。
   - [handle_watcher](file://crates/sw-core/src/session_manager.rs#L2939-L2965) → [scan_completed](file://crates/sw-core/src/session_manager.rs#L2973-L3032) 共三段：
     - `recheck_names`（`:2974-2985`）：僅由 `DeviceClaim::Attaching`（`:3067`）或 `resume_name_wait`（`:835`）寫入；結算後呼叫 `update_devices(&raw)` 一次並以新分類覆寫 `recheck_names`。對沒有 session 的板子，`prev` 與 `current` 同鍵同 `real_path`，`added`／`changed`／`settled_now` 皆空，不會呼叫 `spawn_attach`。
     - `settling`（`:2994-3004`）：到期即移除（`!done`）；[track_settling_locked](file://crates/sw-core/src/session_manager.rs#L3310-L3322) 只在 `inner.devices.get(key)` 不存在或 `device_identity` 改變時新加入，已處理過的無 session 板子不會再次進入 `settling`。
     - H6 補排（`:3005-3024`）：已限定同板 override，對沒有 session 的非同板裝置不再觸發，且鎖順序皆為 `inner` → `legacy_overrides`，無死鎖風險。

4. **必跑驗證與實跑結果**：
   共同環境：`CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-420-yaml-target-authority-target`、`CARGO_INCREMENTAL=0`、PATH 移除 `/mnt/*`，均經 `~/b-log/rust-refactor/exec/v053/bin/light-slot` 依序執行（rc 皆為 0；log 含工作樹路徑 `Compiling sw-core`）。本輪未新增或修改任何 Python 測試檔，未跑 pytest。

| 命令（省略環境變數與 `light-slot` 前綴） | 最後結果行 |
|---|---|
| `cargo test --locked -p sw-core --features test-fakes --test i420_yaml_target_authority` | `test result: ok. 78 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.33s` |
| `cargo test --locked -p sw-core --features test-fakes --test session_manager` | `test result: ok. 152 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.62s` |
| `python3 -m tools.contracts check`（直接執行） | `"findings":[],"ok":true`（exit code 0） |

## 既有碼待辦（不計入結論）

- 本輪 `5a68a6fd` 於 [i420_yaml_target_authority.rs](file://crates/sw-core/tests/i420_yaml_target_authority.rs#L1895-L1937) 新增 2 支測試，併入既有待登記清單（L1 鎖、`coverage_map`、三支釘值測試；該檔本分支新增測試累計由前輪 35 支增為 37 支）：
  - `i420_h6_override_to_other_board_does_not_reprobe_undetected_board`
  - `i420_h6_override_to_other_board_warns_max_sessions_once`
- 既有 `recheck_names`／`holding_locked` 路徑（[session_manager.rs](file://crates/sw-core/src/session_manager.rs#L2974-L2985)、[session_manager.rs](file://crates/sw-core/src/session_manager.rs#L3413-L3424)，非本輪變更）：若某動態 session 處於 `FLASHING`／`RECOVERING`（或裝置在 `unconfirmed_closes`）、`workers` 為空且 `!handle_in_transit`，同時該板有另一個 YAML target 宣告的別名，則 `holding_locked` 回傳 `Pending`（`DeviceClaim::Attaching`），使每輪 `scan_completed` 都會以 `raw_devices` 重跑一次 `update_devices`（雖不觸發 `spawn_attach`、零開埠、零 TX，但會多做一次快照重算與狀態查詢）。
- 其餘既有待辦（`V053-3d126be-2`～`4`、`update_devices`／`close_parked_for_bind` 的 token 比對、H7 衝突檢查前先取消本 session 舊作業等）沿用前輪清單，不重複展開。

## 對裁決的異議（不計入結論）

無

結論：可放行
