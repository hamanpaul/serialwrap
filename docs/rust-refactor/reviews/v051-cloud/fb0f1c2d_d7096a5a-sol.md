> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-1ec1992-1 | High | 已修 `914fe072` | 0 | 本輪未改必要集合或 selector。 |
| V051-1ec1992-2 | High | 已修 `914fe072` | 0 | 既有 20 次紀錄仍在歷史中；本輪未重跑。 |
| V051-1ec1992-3 | Low | 已修 `914fe072` | 0 | 未重新加入撤回的描述。 |
| V051-914fe07-1 | Medium | 已修 `f06eb10b` | 0 | 本輪未改 JUnit 缺漏判斷。 |
| V051-854e1bb-1 | High | 已修 `833c8fc7` | 0 | 本輪未改掃描觀測器。 |
| V051-854e1bb-2 | High | 已修 `853153af` | 0 | 本輪未修改 `crates/`。 |
| V051-854e1bb-3 | Medium | 已修 `833c8fc7` | 0 | 前輪證據修正保留；本輪新增驗收證據的追溯問題見 B。 |
| V051-854e1bb-4 | Medium | 已修 `833c8fc7` | 0 | 本輪未改 console 診斷路徑。 |
| V051-fb0f1c2-1 | High | 已修 `d7096a5a` | 0 | 準備器以隔離 worktree 建舊版，實際 bundle 的 manifest 雜湊與版本紀錄相符；自動入口及本輪驗收證據另有 B 所列缺陷。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 對 finding 先提供紅燈再修正 | 完成 `d7096a5a` | [紅燈紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/v051-ci-thin/evidence/finding-red.log:1) 顯示 CLI／manifest 為 `0.4.1`、daemon 為 `0.5.0`。 |
| 不放寬既有斷言、不刪除或改名測試、不擴大範圍 | 部分完成 | 沒有改動 `crates/` 或刪除測試，但外部 bundle 的既有版本檢查被移除，見 B-2。 |
| finding 對照表與可追溯 commit 的驗收結果 | 部分完成 | 回報有對照表及 `d7096a5a`；實際紀錄的 HEAD 為 `fb0f1c2d`，沒有綁定兩個新增／修改的 helper，見 B-3。此缺口未列入 SPEC-GAPS。 |
| 隔離 worktree 建舊版、原工作樹建新版、清理舊 worktree | 完成 `d7096a5a` | [準備器](tests/contract_blackbox/prepare_v051_ci_thin_bundles.py:150) 與 [準備紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/v051-ci-thin/evidence/bundle-prep-green.log:1)。 |
| 乾淨來源、正式節點與 20 次紀錄 | 部分完成 | 有準備命令、兩版 manifest 雜湊、daemon 版本及 20/20 紀錄；提交追溯與自動準備入口有缺口，見 B-1、B-3。這些缺口未列入 SPEC-GAPS。 |
| 產品 `--version-override` 缺口記入 SPEC-GAPS | 完成 `d7096a5a` | 實作者回報已記錄影響與建議的產品修法；本次沒有修改產品路徑。 |
| 負載程式使用 `nice -n 10` | 完成 `d7096a5a` | 提供的驗收命令紀錄使用 `nice -n 10`；未見本輪另啟 `yes` 負載的紀錄。 |

## B 新發現

1. **V051-d7096a5-1 [High]** [bb_l15.py](tests/contract_blackbox/bb_l15.py:103) — **正式黑箱隔離環境中，自動準備雙版本 bundle 失敗。**未設定 `SW_G5_BUNDLE_OLD/NEW`，並使用指定的外部 `CARGO_TARGET_DIR` 時，`blackbox_sandbox.sh` 只開放工作樹寫入；`update_bundles()` 在建立該目錄的 `pytest-bundles` 時得到 `OSError: [Errno 30] Read-only file system`。本輪以該隔離入口直接呼叫 `update_bundles()` 重現。即使改用工作樹內的 target，linked worktree 的共用 Git 目錄也在唯讀區，`git worktree add` 仍需處理。預期是正式更新測試能取得雙版本 bundle 並執行；實際在準備階段失敗。

   **修法：**讓正式隔離入口在執行測試前於適當的可寫環境準備 bundle，並明確傳入預建路徑；或調整隔離掛載，讓指定 artifact 目錄與必要 Git metadata 可寫。補上使用指定 `CARGO_TARGET_DIR`、未預設 bundle 環境變數的正式入口回歸驗證。

2. **V051-d7096a5-2 [High]** [bb_l15.py](tests/contract_blackbox/bb_l15.py:97) — **外部 bundle 的既有 `current-release.json` 版本檢查被移除。**修前呼叫 `bundle_manifest_path(bundle, expected)`，若 `bin/current-release.json` 存在但 `bundle_version` 錯誤會失敗；修後的 `verify_bundle()` 直接讀預期版本目錄，不檢查該檔。例如 bundle 的 CLI、daemon 和版本目錄均為 `0.4.1`，但 `current-release.json` 宣告 `0.5.0`：原檢查拒絕，修後可通過版本核對。這放寬了既有檢查，違反本項限制。

   **修法：**在新增的 CLI／daemon 實測之外保留原本 `current-release.json` 的解析與預期版本檢查，並以版本不符的受控反例確認拒絕。

3. **V051-d7096a5-3 [High]** [準備紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/v051-ci-thin/evidence/bundle-prep-green.log:1) — **驗收紀錄無法證明執行的是提交 `d7096a5a` 的準備器與測試 helper。**準備和 [20 次紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/v051-ci-thin/evidence/update-rollback-20x.log:1) 均記 `HEAD=fb0f1c2d`；後者的測試檔雜湊與 `d7096a5a` 相符，但紀錄沒有 `prepare_v051_ci_thin_bundles.py` 或 `bb_l15.py` 的執行時雜湊，也沒有足以確認新版建置來源狀態的紀錄。因此無法由現有證據確認 20 次執行使用了提交內的 helper。這是完整性核對要求的驗收追溯缺口，未列入 SPEC-GAPS。

   **修法：**以乾淨的修正提交重新準備兩版 bundle，記錄 HEAD、來源狀態、準備器與相關 helper 的雜湊、完整環境與命令，再以正式節點完成要求的 20 次驗收並綁定兩版 manifest 雜湊。

## 既有碼待辦（不計入結論）

- `mkbundle.sh --version-override` 仍不改變 daemon 編譯版本；依本項裁決交編排者另排。
- console 原始 `aaaa` 根因及 DF-20 鎖集合問題維持前輪待辦。
- Docker／systemd 節點未在本輪執行。

本輪只做了唯讀檢查及 B-1 的定向重現；未跑完整 pytest、Docker 或 bundle 建置。工作樹維持乾淨。

## 對裁決的異議（不計入結論）

無。

結論：需修正