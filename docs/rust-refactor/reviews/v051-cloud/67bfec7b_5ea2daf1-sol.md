> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-1ec1992-1 | High | 已修 `914fe072` | 0 | 本輪未改必要集合或 selector。 |
| V051-1ec1992-2 | High | 已修 `914fe072` | 0 | 本輪未撤銷修正；沿用前輪證據。 |
| V051-1ec1992-3 | Low | 已修 `914fe072` | 0 | 本輪未重新加入撤回的描述。 |
| V051-914fe07-1 | Medium | 已修 `f06eb10b` | 0 | 本輪未改 JUnit 缺漏判斷。 |
| V051-854e1bb-1 | High | 已修 `833c8fc7` | 0 | 本輪未改掃描觀測器。 |
| V051-854e1bb-2 | High | 已修 `853153af` | 0 | 本輪未修改 `crates/`。 |
| V051-854e1bb-3 | Medium | 已修 `833c8fc7` | 0 | 前輪證據修正保留。 |
| V051-854e1bb-4 | Medium | 已修 `833c8fc7` | 0 | 本輪未改 console 診斷路徑。 |
| V051-fb0f1c2-1 | High | 已修 `a289fc19` | 0 | 舊版改從 HEAD 隔離快照建置，不再改寫工作樹 `VERSION`。 |
| V051-d7096a5-1 | High | 未修 | 3 | 一般目錄選取已處理，但目錄搭配 `-m parametrize` 仍漏預建；見 B-1。 |
| V051-d7096a5-2 | High | 已修 `03fd8f49` | 0 | 版本指標檢查保留。 |
| V051-d7096a5-3 | High | 已修 `03fd8f49` | 0 | pair 報告的來源與 manifest 雜湊保留；壓測乾淨狀態另已補證。 |
| V051-03fd8f4-1 | High | 已修 `5ea2daf1` | 0 | 同一份紀錄包含乾淨狀態、HEAD、負載及 20 次結果。 |
| V051-03fd8f4-2 | Medium | 未修 | 2 | 原反例已處理，但完全 deselect 的參數化節點仍可能觸發建置；見 B-1。 |
| V051-03fd8f4-3 | Medium | 已修 `3cfb33e1` | 0 | 成功、失敗與明確保留情境的定向測試通過。 |
| V051-67bfec7-1 | High | 已修 `a289fc19` | 0 | 隔離快照及 SIGTERM 回歸測試保護原工作樹版本。 |
| V051-67bfec7-2 | High | 已修 `a289fc19` | 0 | `.` 與等價根目錄選取已處理；其他 marker 篩選缺陷見 B-1。 |
| V051-67bfec7-3 | Medium | 未修 | 1 | 原列出的 nodeid／deselect 反例已處理，但完全排除的 marker 反例仍觸發建置；見 B-1。 |
| V051-67bfec7-4 | High | 已修 `5ea2daf1` | 0 | 新壓測紀錄有執行前後狀態與來源雜湊。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 各 finding 先紅後修或提出反例 | 部分完成 | 有來源隔離、selector 的修前紅燈與修後測試；marker 篩選仍有 B-1，實作者未列 SPEC-GAPS。 |
| 不放寬既有斷言、不刪除或改名既有測試、不擴大範圍 | 完成 `a289fc19`、`a07065c7`、`5ea2daf1` | 本輪鎖檔 diff 為 add-only；未見既有測試被刪除或改名。 |
| 回報 finding 對照與可追溯 commit | 完成 `5ea2daf1` | 實作者回報列出對照、commit 與紀錄；驗收成立與否依本表及 B 判定。 |
| 目錄選取的雙版本預建與回歸 | 部分完成 | [目錄入口紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/evidence/f6-round2-directory-auto-pair-green-5ea2daf1.log:1)有兩節點通過，但 marker 選取仍漏預建；未列 SPEC-GAPS，見 B-1。 |
| 乾淨 commit、負載與 20 次壓測 | 完成 `5ea2daf1` | [壓測紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/evidence/f6-pressure20-clean-commit-5ea2daf1.log:1)包含 HEAD、工作樹狀態、兩個負載的命令與 PID、nice、存活確認及 20 次結果。 |
| 僅處理本項，sticky retarget 留待後項 | 完成 `5ea2daf1` | 本輪 diff 未見 sticky retarget 修改。 |

本輪自行執行的兩支定向測試為 **33 passed**；使用 `--noconftest`，有四個未載入 marker 設定的警告。另以唯讀呼叫選取函式及 pytest collect-only 重現 B-1。未跑完整 pytest、Docker 或 bundle 建置；工作樹維持乾淨。

## B 新發現

1. **V051-5ea2daf-1 [High]** [blackbox_sandbox.sh:48](scripts/rust/blackbox_sandbox.sh:48) — 預建判斷使用手列 marker，但漏掉 pytest 的 `parametrize` marker。對 `pytest -m parametrize tests/contract_blackbox`，入口實測為 `prepare=no`；pytest collect-only 則確認 [test_rollback_refuses_while_push](tests/contract_blackbox/test_s24_update_rollback.py:540) 的兩個參數化節點會被選中，並走到 `update_bundles()`。在指定的 repo 外 Cargo target 經 sandbox 唯讀掛載時，未預建會使沙箱內建置再次遇到 `EROFS`。反向的 `-m 'not parametrize'` 對同一測試實際完全 deselect，但入口仍判定 `prepare=yes`，可能讓原本不需建置的命令先因工作樹不乾淨或 Cargo 不可用而失敗。

   這也使 brief 要求的目錄選取覆蓋與排除後不建置尚未完成，實作者回報的 SPEC-GAPS 為無。**修法：**依 pytest 實際收集結果判斷 pair 需求，或可靠涵蓋節點所有實際 marker 並避免手列資料失同步；補上正、反向 marker 的入口回歸測試，確認前者預建、後者不建置。

## 既有碼待辦（不計入結論）

- console 原始 `aaaa` 根因與 DF-20 鎖集合問題維持前輪待辦。
- Docker／systemd 與 Windows 原生驗收未在本輪執行。
- sticky retarget 留待下一個獨立項目。

## 對裁決的異議（不計入結論）

無。

結論：需修正