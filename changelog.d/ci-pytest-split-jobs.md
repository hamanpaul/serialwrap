---
type: change
scope: ci
---

`tests.yml` 的 Linux pytest job 拆成兩個平行 job：`pytest`（預設安裝，無 google-re2）與新增的 `pytest-re2`（先安裝 google-re2 再跑，覆蓋 #91 的 re2 線性引擎路徑）。原本兩遍整套 pytest 串在同一個 job，release PR 時已約 4 小時 22 分，Stage 3 T6-1 的測試檔讓每遍再多約 45 分鐘，job 實際超過 GitHub hosted 的 6 小時上限而被中止；依擁有者 2026-12-12 裁決拆成兩個平行 job。

覆蓋不變：兩個 job 的 pytest 命令列（含所有 `--deselect`）逐字相同，只差有無 re2。Stage 3 證據索引逐提交檢查、L1 必要集合鎖只增檢查與 Stage 3 分母鎖只增檢查留在 `pytest` job，鎖檢查維持 `!cancelled()` 條件；兩個 job 互不等待（無 `needs`），因此 PR #278 要求的「第一遍紅時第二遍仍要跑」自然成立，兩個 job 都沒有 `continue-on-error`。`pytest-re2` 是新的 PR check 名稱，分支保護若設有必要檢查須由擁有者另行加入。

同步把釘住「同一 job 兩遍」的 `tests/test_rust_ci_workflow.py` 與 `tests/test_gate_pytest_argv_alignment.py` 改為驗證新的平行結構（兩個 job 存在且無 `needs`、命令列逐字相同、google-re2 只在 `pytest-re2` 且先於 pytest 安裝、鎖檢查只在 `pytest` 並維持 `!cancelled()`、無 `continue-on-error`），並加入 40 個對 workflow 的破壞案例（含 `pytest`／`pytest-re2` 的步驟序列釘死），每個都必須被拒絕。`release.yml` 的 publish job 仍是同 job 兩遍，不在本次範圍。
