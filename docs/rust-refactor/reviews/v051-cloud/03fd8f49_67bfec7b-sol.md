> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-1ec1992-1 | High | 已修 `914fe072` | 0 | 本輪未改必要集合或 selector。 |
| V051-1ec1992-2 | High | 已修 `914fe072` | 0 | 既有紀錄保留；本輪未重跑。 |
| V051-1ec1992-3 | Low | 已修 `914fe072` | 0 | 本輪未重新加入撤回的描述。 |
| V051-914fe07-1 | Medium | 已修 `f06eb10b` | 0 | 本輪未改 JUnit 缺漏判斷。 |
| V051-854e1bb-1 | High | 已修 `833c8fc7` | 0 | 本輪未改掃描觀測器。 |
| V051-854e1bb-2 | High | 已修 `853153af` | 0 | 本輪未修改 `crates/`。 |
| V051-854e1bb-3 | Medium | 已修 `833c8fc7` | 0 | 前輪證據修正保留。 |
| V051-854e1bb-4 | Medium | 已修 `833c8fc7` | 0 | 本輪未改 console 診斷路徑。 |
| V051-fb0f1c2-1 | High | 未修 | 1 | 本輪撤除隔離 worktree，改寫原工作樹的 `VERSION`；見 B-1。 |
| V051-d7096a5-1 | High | 未修 | 2 | 指定的 `tests/` 與 `tests/contract_blackbox` 選取已處理，但 `.` 選取整個測試樹仍漏預建；見 B-2。 |
| V051-d7096a5-2 | High | 已修 `03fd8f49` | 0 | 版本指標檢查保留。 |
| V051-d7096a5-3 | High | 已修 `03fd8f49` | 0 | pair 報告的 HEAD、來源與 manifest 雜湊仍保留；本輪壓測執行時的乾淨狀態另見 B-4。 |
| V051-03fd8f4-1 | High | 未修 | 1 | 新紀錄已補負載命令、PID、nice 與 20 次結果，但未證明壓測執行時工作樹乾淨；見 B-4。 |
| V051-03fd8f4-2 | Medium | 未修 | 1 | collect-only 已處理，但同檔不需 pair 的節點及節點層 deselect 仍觸發建置；見 B-3。 |
| V051-03fd8f4-3 | Medium | 已修 `3cfb33e1` | 0 | 成功、失敗與明確保留情境有定向測試；本輪相關測試通過。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 四項 finding 先紅後修或附反例 | 部分完成 | [紅燈紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/evidence/f6-red-sandbox-pair-valid.log:1)有 10 failed、2 passed；仍有 B-2、B-3 選取反例及 B-4 證據缺口，回報未列 SPEC-GAPS。 |
| 不削弱斷言、不刪改既有測試、不擴大範圍 | 部分完成 | L1 鎖 diff 為 add-only，既有測試未刪改；但 `67bfec7b` 撤除既有舊版隔離建置，見 B-1；回報未列 SPEC-GAPS。 |
| finding 對照與可追溯驗收 | 完成 `3cfb33e1`、`67bfec7b` | 實作者回報列出對照、SHA 與紀錄；各驗收是否成立依本表和 B 判定。 |
| `tests/` 與黑箱目錄的 pair 預建 | 部分完成 | `3cfb33e1` 有兩種目錄的模擬回歸；[實跑紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/evidence/f6-clean-commit-directory-preflight.log:1)顯示黑箱目錄 3 passed。其他可選取全部測試的入口仍有 B-2；回報未列 SPEC-GAPS。 |
| 乾淨 commit、負載與 20 次壓測 | 部分完成 | [新紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/evidence/f6-pressure20-clean-commit-rerun.log:1)有兩個負載的命令、PID、nice、逐輪存活及 20/20；乾淨狀態缺口見 B-4，回報未列 SPEC-GAPS。 |
| 僅處理本項四個 finding，不處理 sticky retarget | 部分完成 | diff 未見 sticky retarget 修改；但本輪撤除先前要求的隔離建置，見 B-1，回報未列 SPEC-GAPS。 |

本輪定向測試為 **15 passed**；因使用 `--noconftest`，有四個未知 marker 警告。另以唯讀方式直接執行選取函式重現 B-2、B-3。未跑完整 pytest、Docker 或 bundle 建置；工作樹維持乾淨。

## B 新發現

1. **V051-67bfec7-1 [High]** [prepare_v051_ci_thin_bundles.py:220](tests/contract_blackbox/prepare_v051_ci_thin_bundles.py:220) — 舊版建置直接將原工作樹 `VERSION` 改成 `0.4.1`。若建置中收到 `SIGTERM`，Python 預設終止不會執行此 `finally`，原本的 `0.5.0` 可能留成 `0.4.1`；若其他工作同時修改該檔，`finally` 也會覆寫其新內容。這撤銷了前輪確認的隔離 worktree 保護。**修法：**恢復從隔離來源建舊版、從原工作樹建新版；測試中斷及原工作樹版本不受影響，並移除要求「不建立 worktree」的新增測試限制。

2. **V051-67bfec7-2 [High]** [blackbox_sandbox.sh:120](scripts/rust/blackbox_sandbox.sh:120) — `pytest -q .` 會選取測試樹，但 selector `.` 不匹配 `tests` 或黑箱目錄，因此不預建 pair。唯讀呼叫選取函式的實測結果為 `prepare=no`；執行到 `update_bundles()` 後會在唯讀 sandbox 內嘗試建 pair，重現原本的 `EROFS` 路徑。**修法：**正規化 pytest 選取路徑，涵蓋 repo 根目錄及其等價寫法；補一支由入口驗證 `.` 能取得預建 pair 的回歸測試。

3. **V051-67bfec7-3 [Medium]** [blackbox_sandbox.sh:123](scripts/rust/blackbox_sandbox.sh:123) — selector 在判斷前被截掉 `::` 後的節點，且節點層 `--deselect` 被忽略。例如只選 `test_cli_mgmt_update.py::test_fresh_install_blackbox`，該測試使用 `SW_BUNDLE`、不使用 pair，實測仍得到 `prepare=yes`；完全 deselect 指定雙版本節點也得到 `prepare=yes`。若工作樹非乾淨或 Cargo 不可用，原本可執行的單一節點會在 pytest 啟動前失敗。**修法：**保留並判斷完整 nodeid、deselect 與實際選取結果，補上述兩個反例。

4. **V051-67bfec7-4 [High]** [壓測紀錄:4](~/.cache/serialwrap-cargo/v051-ci-thin/evidence/f6-pressure20-clean-commit-rerun.log:4) — 紀錄有 HEAD 和單一測試檔雜湊，但沒有壓測當下的工作樹狀態或所有實際載入來源的雜湊；`git rev-parse HEAD` 不會揭露未提交修改。因此目前可確認 20 次與負載，無法確認它們是在要求的乾淨 commit 來源上執行；實作者也未列 SPEC-GAPS。**修法：**補交同次執行前後可追溯的乾淨狀態證據；若不存在，以乾淨 commit 重跑，將 `git status`、HEAD、負載資料與 20 次結果放在同一紀錄。

## 既有碼待辦（不計入結論）

- console 原始 `aaaa` 根因與 DF-20 鎖集合問題維持前輪待辦。
- Docker／systemd 節點與 Windows 原生收集未在本輪執行。
- sticky retarget 屬下一個獨立項目，本輪未處理。

## 對裁決的異議（不計入結論）

無。

結論：需修正