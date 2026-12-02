> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V051-e7474fc-1 | High | 已修 348e5bed | 0 | 失敗的 adopt 改以 actor 立即回饋執行 detach，不再依賴滿載的 control／data lane。兩種滿載交錯測試在修正前分別重現 lease 殘留及 console＋lease 殘留；本次 Linux 定向測試通過。見 [撤回實作](crates/sw-core/src/session_manager.rs:6439)、[回歸測試](crates/sw-daemon/tests/rpc_console.rs:242)。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1. 兩個時間窗的決定性紅燈與回歸 | 完成 e7474fc2 | [原鎖定案例](crates/sw-daemon/tests/rpc_console.rs:181)固定 timeout 勝出；[收養勝出](crates/sw-daemon/tests/rpc_console.rs:364)及 [timeout 清理前收養勝出](crates/sw-daemon/tests/rpc_console.rs:400)測試成功回覆。前輪已核對修前紅燈。 |
| 2. 原子處理 timeout 與 handoff | 完成 e7474fc2、348e5bed | [per-token 狀態](crates/sw-core/src/session_manager.rs:244)決定勝方；本輪補上滿載時可靠撤回及兩支測試。 |
| 3. 原鎖定節點 Linux、Windows 通過且斷言不放寬 | 完成 e7474fc2、348e5bed | 原有 PTY、console、lease 與後續 attach 斷言保留。本次 Linux 定向實跑通過；實作者 [執行紀錄](~/b-log/rust-refactor/exec/v051/r2f5/r2f5-i1/round-2.log:22799)記錄 Windows `rpc_console` 55/55，後續重跑同為 55/55；本次未自行重跑 Windows。 |
| 4. 指定 changelog fragment | 完成 e7474fc2 | [fragment](changelog.d/v051-rc2-attach-timeout.md:1)為 `type: fix`、`scope: console`。 |
| 5. 新節點以 add-only 登記 | 部分完成 | 四個新節點均未進 [L1 鎖檔](tests/acceptance/l1_required.lock.json:3497)。實作者已列 SPEC-GAP：Linux 收集與舊鎖有 18 個 ID 差異；Windows 完整收集因 staging 複製失敗中止。 |

本次實跑 Linux `rpc_console` 的 `attach_` 篩選：**21 passed**。未跑完整 pytest、Docker、bundle 或 Windows 測試；工作樹乾淨。

## B 新發現

NO FINDINGS

## 既有碼待辦（不計入結論）

- L1 四個新節點仍須登記。現有裁決已授權更正 i294 的 18 個錯誤 nodeid；這與本包只能 add-only 的限制及 Windows 收集失敗須在整合時一併處理。結構檢查通過不代表新節點已納入 gate。
- 既有的 hub 佇列滿載路徑中，adopt 失敗後仍可能先回傳成功 payload，再撤回 console；此行為在起點 `35d276bd` 即存在，本輪未引入。位置見 [adopt 失敗處理](crates/sw-core/src/session_manager.rs:6410)與 [原回覆效果](crates/sw-core/src/session_core/console.rs:1283)。

## 對裁決的異議（不計入結論）

無。

結論：可放行