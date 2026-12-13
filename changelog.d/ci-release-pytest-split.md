---
type: change
scope: ci
---

`release.yml` 的 `publish` job 把兩遍整套 pytest 拆成兩個平行測試 job，比照 PR #366 對 `tests.yml` 的拆法：新增 `publish-pytest`（預設安裝，無 google-re2）與 `publish-pytest-re2`（先安裝 google-re2 再跑，覆蓋 #91 的 re2 線性引擎路徑）。原本兩遍串在 `publish` 同一個 job，`tests.yml` 的同樣結構已實際超過 GitHub hosted 的 6 小時上限而被中止；`publish` 只在 tag push、正式版、無有效 RC 的回退路徑才執行，風險相同，依擁有者 2026-12-13 裁決拆開。

覆蓋不變：兩個測試 job 的 pytest 命令列（含所有 `--deselect`）與測試相依安裝，和 `tests.yml` 的 `pytest`／`pytest-re2` 逐字相同；兩個 job 的 `if` 與 `publish` 逐字相同（含 `github.event_name == 'push'`，`workflow_dispatch` 補件路徑與 RC tag 都不觸發）、互不等待（無 `needs`）、沒有 `continue-on-error`。相較原本的 `publish` job，兩個測試 job 另設 job 層 `permissions: contents: read` 與 checkout 的 `persist-credentials: false`，讓只跑測試的 job 不持有 workflow 層 `contents: write` 權杖，權限範圍與 `tests.yml` 一致。測試相依不再含 `build`（沒有測試依賴它），改由 `publish` 的「安裝 build 相依」步驟安裝。

發布安全：`publish` 的 `needs` 加入兩個測試 job，`if` 維持不變且不得加入 `always()`、`!cancelled()` 等狀態函式，保持 GitHub 預設的隱含 `success()`，因此任一測試 job 失敗或被略過時，`publish`、`publish-windows-exe`、`publish-linux-bundle` 與 `publish-windows-bundle` 都不會執行。`publish` 其餘步驟順序不變：驗證 tag、安裝 build 相依、build wheel、建 Release、上傳；job 名稱 `publish` 保留，下游 job 的 `needs: publish` 不變。

同步在 `tests/test_rust_ci_workflow.py` 新增 `_assert_release_publish_split` 結構不變式與 63 個對 `release.yml` 的破壞案例（每個都必須被拒絕，含三個 job 同時加 `always()`、三個 `if` 同時以 `||` 放寬、兩個測試 job 同時改成同一個錯誤命令列、re2 安裝搬進 `publish-pytest`、舊的單 job 兩遍結構等；`publish`、`publish-windows-exe`、`publish-linux-bundle` 的 `if` 釘成原條件 literal，不只比對子字串），並強化 `tests/test_gate_pytest_argv_alignment.py`（release 兩個測試 job 的命令列逐字等於 CI 且 `--deselect` 精確，`publish` 零條 pytest）、`tests/test_release_workflow.py` 與 `tests/test_release_rc_workflow.py`（補件與 RC 不觸發的 job 清單納入兩個測試 job）。`docs/rust-refactor/inventory/10-gaps.md` 的 release publish 流程描述同步改為新結構。
