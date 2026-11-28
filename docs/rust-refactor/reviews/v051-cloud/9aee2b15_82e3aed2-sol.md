> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-1ec1992-1 | High | 已修 `914fe072` | 0 | 本輪未撤銷修正。 |
| V051-1ec1992-2 | High | 已修 `914fe072` | 0 | 本輪未撤銷修正。 |
| V051-1ec1992-3 | Low | 已修 `914fe072` | 0 | 本輪未重新加入撤回的描述。 |
| V051-914fe07-1 | Medium | 已修 `f06eb10b` | 0 | JUnit 缺漏判斷未改。 |
| V051-854e1bb-1 | High | 已修 `833c8fc7` | 0 | 掃描觀測器未改。 |
| V051-854e1bb-2 | High | 已修 `853153af` | 0 | 本輪未改產品程式。 |
| V051-854e1bb-3 | Medium | 已修 `833c8fc7` | 0 | 修正保留。 |
| V051-854e1bb-4 | Medium | 已修 `833c8fc7` | 0 | console 診斷路徑未改。 |
| V051-fb0f1c2-1 | High | 已修 `a289fc19` | 0 | 來源隔離修正保留。 |
| V051-d7096a5-1 | High | 已修 `c9ec63be` | 0 | 裁決指定的收集矩陣未改。 |
| V051-d7096a5-2 | High | 已修 `03fd8f49` | 0 | 版本核對未改。 |
| V051-d7096a5-3 | High | 已修 `03fd8f49` | 0 | pair 報告與壓測證據未改。 |
| V051-03fd8f4-1 | High | 已修 `5ea2daf1` | 0 | 壓測紀錄未改。 |
| V051-03fd8f4-2 | Medium | 已修 `c9ec63be` | 0 | 完全 deselect 回歸未改。 |
| V051-03fd8f4-3 | Medium | 已修 `3cfb33e1` | 0 | pair 清理邏輯未改。 |
| V051-67bfec7-1 | High | 已修 `a289fc19` | 0 | 來源隔離修正保留。 |
| V051-67bfec7-2 | High | 已修 `a289fc19` | 0 | 根目錄選取修正保留。 |
| V051-67bfec7-3 | Medium | 已修 `c9ec63be` | 0 | marker 回歸未改。 |
| V051-67bfec7-4 | High | 已修 `5ea2daf1` | 0 | 壓測紀錄未改。 |
| V051-5ea2daf-1 | High | 已修 `c9ec63be` | 0 | 正、反向 marker 回歸未改。 |
| V051-c9ec63b-1 | High | 已修 `0b602dbf` | 0 | 根目錄及 `env --chdir` 修正未改。 |
| V051-c9ec63b-2 | High | 已修 `251442d9` | 0 | ini 日誌與 coverage 報告隔離修正未改。 |
| V051-9aee2b1-1 | High | 未修 | 1 | 已重新讀取收尾狀態，但 pre-take 的原精確期望改為 `DETACHED`；見 B-1。 |
| V051-9aee2b1-2 | High | 未修 | 1 | 補交的 patch 可追溯，但重現的是另一個斷言失敗，仍無法核對原始 `ATTACHING` 受控紅燈；見 B-2。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 判斷 `ATTACHING` 為過渡狀態或取消後重開 | 部分完成 | 原始紅燈只記錄一次 `ATTACHING`，沒有該次開埠次數及可核對的測試內容。新紅燈的 `DETACHED`、零開埠證據屬另一個交錯，不能單獨證明原失敗的原因；見 B-2。 |
| 固定原失敗交錯並留下確定性修前紅燈 | 部分完成 | [原紅燈紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/f5-evidence/red-controlled.log)缺少可核對來源；[新紅燈紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/f5-evidence/red-controlled-v2.log)五次皆為 `DETACHED` 對 `RECOVERING` 的失敗，見 B-2。 |
| 依 (a) 修正同步點且不放寬原斷言 | 部分完成 | `82e3aed2` 加入最終狀態讀取，但 pre-take 收尾後的精確期望已改變；未列 SPEC-GAP，見 B-1。 |
| 整檔、50 次與鎖檔驗收 | 完成 `82e3aed2` | [整檔重跑紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/f5-evidence/session-manager-final-retry.log)為 149 passed，測試雜湊與最終檔案一致；[提交後紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/f5-evidence/repeat-50-final-82e3aed2.log)為 50/50；[鎖檔檢查](~/.cache/serialwrap-cargo/v051-ci-thin/f5-evidence/regen-lock-check-precommit.log)通過。上述綠燈受 B-1 限制。 |
| 變更範圍與節點登錄 | 完成 `82e3aed2` | 本輪只改目標測試與 changelog；未改產品 `src/`，也未新增節點或修改鎖檔。 |

## B 新發現

1. **V051-82e3aed-1 [High]** [session_manager.rs](crates/sw-core/tests/session_manager.rs:790) — pre-take 在起點 `251442d9` 的精確斷言是：attach worker 收尾後讀取公開狀態，期望 `RECOVERING`。本輪改為 worker 放行**前**斷言 `RECOVERING`，收尾後則期望 `DETACHED`。補交的紅燈實際顯示收尾後 `DETACHED` 會讓原精確期望失敗，而本輪測試接受它，故既有收尾判準已改變。brief 不允許放寬原斷言；前輪也要求若不同事件順序無法維持原期望，應交編排者裁決。**確切修法：**保留原收尾後精確斷言並修正同步；若受控交錯的合法終態確為 `DETACHED`，保留證據、列入 SPEC-GAP，交編排者裁決後再調整期望。

2. **V051-82e3aed-2 [High]** [red-controlled-v2.log](~/.cache/serialwrap-cargo/v051-ci-thin/f5-evidence/red-controlled-v2.log:1) — 補交的 patch 可從 `9aee2b15` 測試重建，重建後 SHA-256 與紀錄一致；但它把收尾狀態讀取改到 `DETACHED` 之後，五次紅燈均因新測試的 `RECOVERING` 精確期望失敗。原始問題則是在起點收尾時觀察到 `ATTACHING`。因此這份證據不能證明原始 `ATTACHING` 交錯可確定重現，也不能證明該次沒有重開新路徑；原紅燈仍缺可核對的測試內容及開埠次數。此缺口未列入實作者的 SPEC-GAPS。**確切修法：**補交可核對雜湊的起點受控測試或 patch，重複重現原始 `ATTACHING` 失敗並記錄同次新路徑開埠次數，再以修正驗證相同交錯；若原證據無法取得或無法重現，列 SPEC-GAP 與實際嘗試，交編排者裁決。

## 既有碼待辦（不計入結論）

- 正式命令使用 `env -i` 時會清除入口 export 的 bundle pair。
- `test_blackbox_sandbox_pair.py` 的既有測試替身缺少預收集 plugin 與 pair fixture。
- self-test flaky，以及 Docker、systemd、Windows 原生驗收屬後續項。

本次定向重跑目標節點為 **1 passed**；未跑完整 pytest、Docker、bundle 或真實 UART 測試。核對 patch 時，工具曾意外在工作樹建立 reject 暫存檔，已立即移除；最後 `git status` 為乾淨。

## 對裁決的異議（不計入結論）

無。

結論：需修正